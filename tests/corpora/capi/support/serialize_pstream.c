// Persistent streams a package makes: R_InitOutPStream/R_Serialize and
// R_InitInPStream/R_Unserialize over a memory buffer, with the stream's
// own callbacks and persistent-name hooks. The "direct" hooks are
// nanonext's (src/core.c: nano_serialize_hook, nano_unserialize_hook):
// they write and read the stream themselves, in the middle of the
// serializer's bytes. R: main/serialize.c.
#define R_NO_REMAP
#include <R.h>
#include <Rinternals.h>
#include <limits.h>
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
    while (n < b->cur + need) {
        if (n > SIZE_MAX / 2) Rf_error("ps: out of memory");
        n *= 2;
    }
    unsigned char *p = realloc(b->buf, n);
    if (!p) Rf_error("ps: out of memory");
    b->buf = p;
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

// the PERSISTSXP item nanonext writes ahead of its payload: the flags of a
// PERSISTSXP, a string vector (0, then length 1) of one CHARSXP of
// PERSIST_NAME_LEN characters, the payload's size in decimal
enum {
    PERSIST_FLAGS = 247,      // PERSISTSXP
    PERSIST_VEC_PAD = 0,      // InStringVec's leading 0
    PERSIST_VEC_LEN = 1,      // one name
    PERSIST_NAME_LEN = 20,    // "%020llu"
    DIRECT_TAG = 7            // nanonext's marker after the payload
};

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
    if (size > INT_MAX) Rf_error("ps: a payload over INT_MAX bytes");
    char size_string[PERSIST_NAME_LEN + 1];
    snprintf(size_string, sizeof(size_string), "%020llu", (unsigned long long) size);
    int flags = PERSIST_FLAGS, pad = PERSIST_VEC_PAD, len = PERSIST_VEC_LEN,
        ichar = CHARSXP, nlen = PERSIST_NAME_LEN, tag = DIRECT_TAG;
    R_outpstream_t s = cur_out;
    s->OutBytes(s, &flags, sizeof(int));
    s->OutBytes(s, &pad, sizeof(int));
    s->OutBytes(s, &len, sizeof(int));
    s->OutBytes(s, &ichar, sizeof(int));
    s->OutBytes(s, &nlen, sizeof(int));
    s->OutBytes(s, size_string, PERSIST_NAME_LEN);
    s->OutBytes(s, RAW(out), (int) size);
    s->OutBytes(s, &tag, sizeof(int));
    UNPROTECT(2);
    return R_BlankScalarString;
}

static SEXP direct_restore(SEXP x, SEXP data) {
    R_inpstream_t s = cur_in;
    uint64_t size = strtoull(CHAR(STRING_ELT(x, 0)), NULL, 10);
    if (size > INT_MAX) Rf_error("ps: a payload over INT_MAX bytes");
    SEXP raw = PROTECT(Rf_allocVector(RAWSXP, (R_xlen_t) size));
    s->InBytes(s, RAW(raw), (int) size);
    int tag;
    s->InBytes(s, &tag, 4);
    char skip[PERSIST_NAME_LEN];
    s->InBytes(s, skip, PERSIST_NAME_LEN);
    SEXP e = PROTECT(R_NewEnv(R_GlobalEnv, FALSE, 0));
    Rf_setAttrib(e, Rf_install("payload"), raw);
    SEXP t = PROTECT(Rf_ScalarInteger(tag));
    Rf_setAttrib(e, Rf_install("tag"), t);
    UNPROTECT(3);
    return e;
}

static SEXP (*hook_of(int h, int in))(SEXP, SEXP) {
    switch (h) {
    case 1: return in ? restore_hook : name_hook;
    case 2: return in ? direct_restore : direct_hook;
    default: return NULL;
    }
}

// the stream's buffer, freed however the (un)serialization ends
// (R_ExecWithCleanup's cleanup runs on an error's jump too)
static void free_buf(void *p) {
    pbuf *b = p;
    free(b->buf);
    b->buf = NULL;
}

typedef struct {
    SEXP x;
    R_outpstream_t out;
    pbuf *b;
} ser_args;

static SEXP do_serialize(void *p) {
    ser_args *a = p;
    R_Serialize(a->x, a->out);
    Rprintf("serialized %llu bytes: %d OutBytes, %d OutChar\n", (unsigned long long) a->b->cur, a->b->nbytes,
            a->b->nchar);
    SEXP r = Rf_allocVector(RAWSXP, (R_xlen_t) a->b->cur);
    if (a->b->cur) memcpy(RAW(r), a->b->buf, a->b->cur);
    return r;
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
    // the hook's data: the stream holds it while R_Serialize allocates
    SEXP data = PROTECT(h ? Rf_mkString("out") : R_NilValue);
    R_InitOutPStream(&out, (R_pstream_data_t) &b, (R_pstream_format_t) Rf_asInteger(type),
                     Rf_asInteger(version), out_char, out_bytes, hook_of(h, 0), data);
    ser_args a = {x, &out, &b};
    SEXP r = R_ExecWithCleanup(do_serialize, &a, free_buf, &b);
    UNPROTECT(1);
    return r;
}

// unserialize from a raw vector: type, hook, alloc (each read allocates),
// fail_at (a read past this offset errors), which (1: InBytes only, 0: both)
typedef struct {
    R_inpstream_t in;
    pbuf *b;
} unser_args;

static SEXP do_unserialize(void *p) {
    unser_args *a = p;
    SEXP v = PROTECT(R_Unserialize(a->in));
    in_type = (int) a->in->type;
    Rprintf("unserialized %llu of %llu bytes\n", (unsigned long long) a->b->cur, (unsigned long long) a->b->len);
    UNPROTECT(1);
    return v;
}

SEXP ps_unserialize(SEXP raw, SEXP type, SEXP hook, SEXP alloc, SEXP fail_at, SEXP which) {
    // everything that can raise an error before the buffer is made, so
    // free_buf (armed by R_ExecWithCleanup below) is its only owner
    pbuf b = {0};
    b.alloc = Rf_asInteger(alloc);
    b.fail_at = Rf_asInteger(fail_at);
    int h = Rf_asInteger(hook), w = Rf_asInteger(which), itype = Rf_asInteger(type);
    const Rbyte *src = RAW(raw);
    b.len = (size_t) XLENGTH(raw);
    struct R_inpstream_st in;
    cur_in = &in;
    in_nchar = in_nbytes = 0;
    in_type = -1;
    // the hook's data: the stream holds it while R_Unserialize allocates
    // (and in_check allocates on purpose)
    SEXP data = PROTECT(h ? Rf_mkString("in") : R_NilValue);
    b.buf = malloc(b.len ? b.len : 1);
    if (!b.buf) Rf_error("ps: out of memory");
    if (b.len) memcpy(b.buf, src, b.len);
    R_InitInPStream(&in, (R_pstream_data_t) &b, (R_pstream_format_t) itype,
                    w == 1 ? NULL : in_char, in_bytes, hook_of(h, 1), data);
    unser_args a = {&in, &b};
    SEXP v = R_ExecWithCleanup(do_unserialize, &a, free_buf, &b);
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
