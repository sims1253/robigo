// Persistent streams a package makes: R_InitOutPStream/R_Serialize and
// R_InitInPStream/R_Unserialize over a memory buffer, with the stream's
// own callbacks and persistent-name hooks. The "direct" hooks are
// nanonext's (src/core.c: nano_serialize_hook, nano_unserialize_hook):
// they write and read the stream themselves, in the middle of the
// serializer's bytes. R: main/serialize.c.
#define R_NO_REMAP
#include <R.h>
#include <Rinternals.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>

typedef struct {
    unsigned char *buf;
    size_t len, cur;
    int nchar, nbytes;   // calls of OutChar / OutBytes (or InChar / InBytes)
    int alloc;           // each read allocates (a collection may come)
    int fail_at;         // a read at or past this offset fails (0: never)
} pbuf;

static SEXP direct_fun;  // the R function a direct hook calls
static R_outpstream_t cur_out;
static R_inpstream_t cur_in;
static int out_fail;               // the OutBytes call that fails (0: none)
static int out_calls;              // OutBytes calls of the last serialize
static int in_nchar, in_nbytes;    // InChar / InBytes calls of the last unserialize
static int in_type;                // the stream's type after the last unserialize

static void grow(pbuf *b, size_t need) {
    if (b->cur + need <= b->len) return;
    size_t n = b->len ? b->len : 64;
    while (n < b->cur + need) n *= 2;
    b->buf = realloc(b->buf, n);
    b->len = n;
}

static void out_char(R_outpstream_t s, int c) {
    pbuf *b = s->data;
    b->nchar++;
    grow(b, 1);
    b->buf[b->cur++] = (unsigned char) c;
}

static void out_bytes(R_outpstream_t s, void *src, int n) {
    pbuf *b = s->data;
    b->nbytes++;
    out_calls = b->nbytes;
    if (out_fail && b->nbytes == out_fail) Rf_error("ps: write %d failed", out_fail);
    grow(b, (size_t) n);
    memcpy(b->buf + b->cur, src, (size_t) n);
    b->cur += (size_t) n;
}

static void in_check(pbuf *b, size_t n) {
    if (b->alloc) Rf_allocVector(RAWSXP, 4096);
    if (b->fail_at && b->cur + n > (size_t) b->fail_at)
        Rf_error("ps: read past offset %d", b->fail_at);
    if (b->cur + n > b->len) Rf_error("ps: read past the end");
}

static int in_char(R_inpstream_t s) {
    pbuf *b = s->data;
    b->nchar++;
    in_nchar++;
    in_check(b, 1);
    return b->buf[b->cur++];
}

static void in_bytes(R_inpstream_t s, void *dst, int n) {
    pbuf *b = s->data;
    b->nbytes++;
    in_nbytes++;
    in_check(b, (size_t) n);
    memcpy(dst, b->buf + b->cur, (size_t) n);
    b->cur += (size_t) n;
}

// a hook that names environments of class "named" by their "name"
// attribute (R's refhook with no writes of its own)
static SEXP name_hook(SEXP x, SEXP data) {
    if (!Rf_inherits(x, "named")) return R_NilValue;
    Rprintf("name_hook (data %s)\n", CHAR(STRING_ELT(data, 0)));
    return Rf_getAttrib(x, Rf_install("name"));
}

static SEXP restore_hook(SEXP x, SEXP data) {
    Rprintf("restore_hook \"%s\" (data %s)\n", CHAR(STRING_ELT(x, 0)), CHAR(STRING_ELT(data, 0)));
    SEXP e = PROTECT(R_NewEnv(R_EmptyEnv, FALSE, 0));
    Rf_setAttrib(e, Rf_install("restored"), x);
    UNPROTECT(1);
    return e;
}

// nanonext's scheme: an object of class "direct" is written by the hook,
// as direct_fun(x)'s raw bytes after a PERSISTSXP header of its own, and
// the hook returns "" (so the serializer writes PERSISTSXP and "" next,
// which the restore hook reads past)
static SEXP direct_hook(SEXP x, SEXP data) {
    if (!Rf_inherits(x, "direct")) return R_NilValue;
    SEXP call = PROTECT(Rf_lang2(direct_fun, x));
    SEXP out = PROTECT(Rf_eval(call, R_GlobalEnv));
    if (TYPEOF(out) != RAWSXP) Rf_error("direct_fun did not return a raw vector");
    uint64_t size = (uint64_t) XLENGTH(out);
    char size_string[21];
    snprintf(size_string, sizeof(size_string), "%020llu", (unsigned long long) size);
    int i0 = 0, i1 = 1, i20 = 20, ichar = CHARSXP, ipersist = 247, tag = 7;
    R_outpstream_t s = cur_out;
    s->OutBytes(s, &ipersist, sizeof(int));
    s->OutBytes(s, &i0, sizeof(int));
    s->OutBytes(s, &i1, sizeof(int));
    s->OutBytes(s, &ichar, sizeof(int));
    s->OutBytes(s, &i20, sizeof(int));
    s->OutBytes(s, size_string, 20);
    s->OutBytes(s, RAW(out), (int) size);
    s->OutBytes(s, &tag, sizeof(int));
    UNPROTECT(2);
    return R_BlankScalarString;
}

static SEXP direct_restore(SEXP x, SEXP data) {
    R_inpstream_t s = cur_in;
    uint64_t size = strtoull(CHAR(STRING_ELT(x, 0)), NULL, 10);
    SEXP raw = PROTECT(Rf_allocVector(RAWSXP, (R_xlen_t) size));
    s->InBytes(s, RAW(raw), (int) size);
    int tag;
    s->InBytes(s, &tag, 4);
    char skip[20];
    s->InBytes(s, skip, 20);
    SEXP e = PROTECT(R_NewEnv(R_GlobalEnv, FALSE, 0));
    Rf_setAttrib(e, Rf_install("payload"), raw);
    Rf_setAttrib(e, Rf_install("tag"), Rf_ScalarInteger(tag));
    UNPROTECT(2);
    return e;
}

static SEXP (*hook_of(int h, int in))(SEXP, SEXP) {
    switch (h) {
    case 1: return in ? restore_hook : name_hook;
    case 2: return in ? direct_restore : direct_hook;
    default: return NULL;
    }
}

// serialize x to a raw vector: type, version, hook (0 none, 1 name, 2
// direct), the function the direct hook calls
SEXP ps_serialize(SEXP x, SEXP type, SEXP version, SEXP hook, SEXP fun) {
    pbuf b = {0};
    struct R_outpstream_st out;
    int h = Rf_asInteger(hook);
    direct_fun = fun;
    cur_out = &out;
    out_calls = 0;
    R_InitOutPStream(&out, (R_pstream_data_t) &b, (R_pstream_format_t) Rf_asInteger(type),
                     Rf_asInteger(version), out_char, out_bytes, hook_of(h, 0),
                     h ? Rf_mkString("out") : R_NilValue);
    R_Serialize(x, &out);
    Rprintf("serialized %d bytes: %d OutBytes, %d OutChar\n", (int) b.cur, b.nbytes, b.nchar);
    SEXP r = PROTECT(Rf_allocVector(RAWSXP, (R_xlen_t) b.cur));
    if (b.cur) memcpy(RAW(r), b.buf, b.cur);
    free(b.buf);
    UNPROTECT(1);
    return r;
}

// unserialize from a raw vector: type, hook, alloc (each read allocates),
// fail_at (a read past this offset errors), which (1: InBytes only, 0: both)
SEXP ps_unserialize(SEXP raw, SEXP type, SEXP hook, SEXP alloc, SEXP fail_at, SEXP which) {
    pbuf b = {0};
    b.len = (size_t) XLENGTH(raw);
    b.buf = malloc(b.len ? b.len : 1);
    if (b.len) memcpy(b.buf, RAW(raw), b.len);
    b.alloc = Rf_asInteger(alloc);
    b.fail_at = Rf_asInteger(fail_at);
    int h = Rf_asInteger(hook), w = Rf_asInteger(which);
    struct R_inpstream_st in;
    cur_in = &in;
    in_nchar = in_nbytes = 0;
    in_type = -1;
    R_InitInPStream(&in, (R_pstream_data_t) &b, (R_pstream_format_t) Rf_asInteger(type),
                    w == 1 ? NULL : in_char, in_bytes, hook_of(h, 1),
                    h ? Rf_mkString("in") : R_NilValue);
    SEXP v = PROTECT(R_Unserialize(&in));
    in_type = (int) in.type;
    Rprintf("unserialized %d of %d bytes\n", (int) b.cur, (int) b.len);
    free(b.buf);
    UNPROTECT(1);
    return v;
}

// the OutBytes call the next serializations fail at (0: none)
SEXP ps_out_fail(SEXP n) {
    out_fail = Rf_asInteger(n);
    return R_NilValue;
}

// OutBytes calls of the last serialization, failed or not
SEXP ps_out_calls(void) {
    return Rf_ScalarInteger(out_calls);
}

// the last unserialization's InChar and InBytes calls and stream type
SEXP ps_in_info(void) {
    SEXP r = Rf_allocVector(INTSXP, 3);
    INTEGER(r)[0] = in_nchar;
    INTEGER(r)[1] = in_nbytes;
    INTEGER(r)[2] = in_type;
    return r;
}
