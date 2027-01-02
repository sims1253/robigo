/* robigo-rtapi's C half (docs/g3.md §3 item 6, §11): the parts of GNU R's
 * C API that are C here, for one of three reasons.
 *
 * - The hot accessors that cannot collect (TYPEOF, LENGTH, INTEGER, CAR,
 *   VECTOR_ELT, SET_VECTOR_ELT, PROTECT, ...): a few loads over robigo's
 *   object layout, as GNU R's own memory.c has them. Their error paths call
 *   an export with a machine entry (lib.rs), from a C frame: no Rust frame
 *   is ever in a C segment. Writes go through the heap's barrier
 *   (robigo_rtapi_store, Rust, which cannot collect).
 * - The variadic functions (Rf_error, Rprintf, ...): the message is
 *   formatted here and handed to a fixed-arity export.
 * - R_UnwindProtect, as GNU R composes it: the protected call and its
 *   context are an export's (robigo_rtapi_unwind_protect), the cleanup is
 *   called from this C frame, so a cleanup that leaves by a longjmp of its
 *   own (cpp11) skips C frames only.
 *
 * GNU R 4.6.2's memory.c, errors.c, printutils.c and context.c are the spec;
 * the declarations here are GNU R's (a test compiles this file with GNU R's
 * Rinternals.h too, which would reject a different one).
 *
 * robigo's object layout is robigo-heap's (its layout module), read from
 * the robigo_layout.h its build writes: the offsets of the header, vector
 * and node words and the header bits. robigo_rtapi_layout is the header's
 * table as this file was compiled with it, which the runtime checks
 * against the heap's (lib.rs, check_layout). */
#include <stdarg.h>
#include <stdbool.h>
#include <stddef.h>
#include <limits.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <wchar.h>
#include <robigo_capi.h>
#include <robigo_layout.h>
#include <Defn.h> /* robigo-rtcore's: RCNTXT, CTXT_CCODE */

/* GNU R's types, unless this file is being checked against GNU R's own
 * headers (crates/robigo-rtapi/tests/capi.rs compiles it with robigo's
 * Rinternals.h forced in, so every definition here must match GNU R's
 * declaration). */
#ifndef R_INTERNALS_H_
#define R_NilValue (robigo_cg->R_NilValue)
#define R_BaseEnv (robigo_cg->R_BaseEnv)
#define R_NamesSymbol (robigo_cg->R_NamesSymbol)
typedef ptrdiff_t R_xlen_t;
typedef unsigned int SEXPTYPE;
typedef int PROTECT_INDEX;
typedef int Rboolean;
typedef enum {
    CE_NATIVE = 0,
    CE_UTF8   = 1,
    CE_LATIN1 = 2,
    CE_BYTES  = 3,
    CE_SYMBOL = 5,
    CE_ANY    = 99
} cetype_t;
typedef struct { double r, i; } Rcomplex;
typedef unsigned char Rbyte;
typedef void *(*DL_FUNC)(void);
#endif

/* ---- the layout ---------------------------------------------------- */

#define RB_OFF_FLAGS ROBIGO_HDR_OFF_FLAGS
#define RB_OFF_EXTRA ROBIGO_HDR_OFF_EXTRA
#define RB_OFF_ATTRIB ROBIGO_HDR_OFF_ATTRIB
#define RB_OFF_LEN ROBIGO_VEC_OFF_LEN
#define RB_OFF_CAR ROBIGO_NODE_OFF_CAR
#define RB_OFF_CDR ROBIGO_NODE_OFF_CDR
#define RB_OFF_TAG ROBIGO_NODE_OFF_TAG
#define RB_OBJECT ROBIGO_FLAG_OBJECT
#define RB_ALTREP ROBIGO_FLAG_ALTREP
#define RB_EXTDATA ROBIGO_FLAG_EXTDATA
#define RB_SEEN_BY_C ROBIGO_EXTRA_SEEN_BY_C
#define RB_OWN_ALTREP ROBIGO_EXTRA_VEC_OWN_ALTREP
#define RB_ALTREP_STORAGE_MASK ROBIGO_EXTRA_VEC_ALTREP_STORAGE_MASK
#define RB_ALTREP_STORAGE_COMPACT_SEQ ROBIGO_EXTRA_VEC_ALTREP_STORAGE_COMPACT_SEQ
#define RB_ALTREP_STORAGE_DEFERRED_STRING ROBIGO_EXTRA_VEC_ALTREP_STORAGE_DEFERRED_STRING
/* `COMPACT_SEQ` is a single bit disjoint from `DEFERRED_STRING` (and `0b11`
 * is never emitted), so testing it compiles to a single `test` instruction
 * matching the pre-#1273 `(RB_EXTRA(x) & RB_OWN_ALTREP)` fast path. */
_Static_assert(RB_ALTREP_STORAGE_COMPACT_SEQ != 0
                   && (RB_ALTREP_STORAGE_COMPACT_SEQ & (RB_ALTREP_STORAGE_COMPACT_SEQ - 1)) == 0,
               "COMPACT_SEQ must be a single bit for single-instruction test");
_Static_assert((RB_ALTREP_STORAGE_COMPACT_SEQ & RB_ALTREP_STORAGE_MASK)
                   == RB_ALTREP_STORAGE_COMPACT_SEQ,
               "COMPACT_SEQ must lie within ALTREP_STORAGE_MASK");
_Static_assert((RB_ALTREP_STORAGE_COMPACT_SEQ & RB_ALTREP_STORAGE_DEFERRED_STRING) == 0,
               "COMPACT_SEQ bit must be disjoint from DEFERRED_STRING");
#define RB_IS_COMPACT_SEQ_EXTRA(x) ((RB_EXTRA(x) & RB_ALTREP_STORAGE_COMPACT_SEQ) != 0)
/* Layout of inline compact sequences (`AltrepStorage::CompactSeq`):
 * data1 is the info, a REALSXP of three */
#define RB_SEQ_LEN ROBIGO_OWN_SEQ_INFO_LENGTH
#define RB_SEQ_FIRST ROBIGO_OWN_SEQ_INFO_FIRST
#define RB_SEQ_INC ROBIGO_OWN_SEQ_INFO_INCREMENT

#define RB_LAYOUT_ENTRY(name) (unsigned long long) (name),
const unsigned long long robigo_rtapi_layout[] = { ROBIGO_LAYOUT_TABLE(RB_LAYOUT_ENTRY) };
const size_t robigo_rtapi_layout_len = sizeof robigo_rtapi_layout / sizeof robigo_rtapi_layout[0];
_Static_assert(sizeof(unsigned long long) == sizeof(uint64_t), "Rust reads the table as u64");
_Static_assert(sizeof robigo_rtapi_layout / sizeof robigo_rtapi_layout[0] == ROBIGO_LAYOUT_COUNT,
               "robigo_layout.h's table and its count differ");

/* The words this file reads, as C sees them: the layout's offsets must be
 * where C's own types put the fields (robigo-heap asserts the same of its
 * #[repr(C)] views). */
struct rb_header { unsigned char type, flags; unsigned short gp, refcnt, extra; SEXP attrib; };
struct rb_vector { struct rb_header h; R_xlen_t length, truelength; };
struct rb_node { struct rb_header h; SEXP car, cdr, tag; };
_Static_assert(offsetof(struct rb_header, flags) == ROBIGO_HDR_OFF_FLAGS, "flags");
_Static_assert(offsetof(struct rb_header, gp) == ROBIGO_HDR_OFF_GP, "gp");
_Static_assert(offsetof(struct rb_header, refcnt) == ROBIGO_HDR_OFF_REFCNT, "refcnt");
_Static_assert(offsetof(struct rb_header, extra) == ROBIGO_HDR_OFF_EXTRA, "extra");
_Static_assert(offsetof(struct rb_header, attrib) == ROBIGO_HDR_OFF_ATTRIB, "ATTRIB");
_Static_assert(sizeof(struct rb_header) == ROBIGO_HDR_SIZE, "the header");
_Static_assert(offsetof(struct rb_vector, length) == ROBIGO_VEC_OFF_LEN, "LENGTH");
_Static_assert(offsetof(struct rb_vector, truelength) == ROBIGO_VEC_OFF_TRUELEN, "TRUELENGTH");
_Static_assert(sizeof(struct rb_vector) <= ROBIGO_VEC_OFF_DATA, "the payload follows the lengths");
_Static_assert(offsetof(struct rb_node, car) == ROBIGO_NODE_OFF_CAR, "CAR");
_Static_assert(offsetof(struct rb_node, cdr) == ROBIGO_NODE_OFF_CDR, "CDR");
_Static_assert(offsetof(struct rb_node, tag) == ROBIGO_NODE_OFF_TAG, "TAG");
_Static_assert(ROBIGO_EXTDATA_OFF_PTR == ROBIGO_VEC_OFF_DATA, "EXTDATA's pointer is where the payload goes");
_Static_assert(ROBIGO_CHAR_OFF_LEN == ROBIGO_VEC_OFF_LEN, "a CHARSXP's LENGTH is a vector's");

#define RB_TYPE(x) (((const unsigned char *) (x))[ROBIGO_HDR_OFF_TYPE])
#define RB_FLAGS(x) (((const unsigned char *) (x))[RB_OFF_FLAGS])
#define RB_FLAGS_MUT(x) (((unsigned char *) (x))[RB_OFF_FLAGS])
#define RB_GP(x) (*(unsigned short *) ((char *) (x) + ROBIGO_HDR_OFF_GP))
#define RB_REFCNT(x) (*(unsigned short *) ((char *) (x) + ROBIGO_HDR_OFF_REFCNT))
#define RB_EXTRA(x) (*(unsigned short *) ((char *) (x) + RB_OFF_EXTRA))
#define RB_WORD(x, off) (*(SEXP *) ((char *) (x) + (off)))
#define RB_LEN(x) (*(R_xlen_t *) ((char *) (x) + RB_OFF_LEN))
#define RB_TRUELEN(x) (*(R_xlen_t *) ((char *) (x) + ROBIGO_VEC_OFF_TRUELEN))
#define RB_IS_ALTREP(x) (RB_FLAGS(x) & RB_ALTREP)
/* where a standard vector's payload is: a CHARSXP's bytes have a layout of
 * their own (robigo-heap's layout::data_off) */
#define RB_DATA_OFF(x) (RB_TYPE(x) == CHARSXP ? ROBIGO_CHAR_OFF_DATA : ROBIGO_VEC_OFF_DATA)
#define RB_DATA(x) ((RB_FLAGS(x) & RB_EXTDATA) ? *(void **) ((char *) (x) + ROBIGO_EXTDATA_OFF_PTR) : (void *) ((char *) (x) + RB_DATA_OFF(x)))

#ifndef R_INTERNALS_H_
enum { NILSXP = 0, SYMSXP = 1, LISTSXP = 2, CLOSXP = 3, ENVSXP = 4, PROMSXP = 5, LANGSXP = 6, SPECIALSXP = 7,
       BUILTINSXP = 8, CHARSXP = 9,
       LGLSXP = 10, INTSXP = 13, REALSXP = 14, CPLXSXP = 15, STRSXP = 16, DOTSXP = 17, VECSXP = 19,
       EXPRSXP = 20, BCODESXP = 21, EXTPTRSXP = 22, WEAKREFSXP = 23, RAWSXP = 24 };
#endif

/* An object C is handed from here on is C's: under ROBIGO_GC_MOVE=1 it is
 * marked so that the debug collector leaves it in place. An immortal object
 * never moves and is not written (H5: symbols are immutable); a frozen one
 * is marked, since a thaw may make it ordinary (Sexp::mark_seen_by_c). */
static inline SEXP seen(SEXP x)
{
    if (__builtin_expect(robigo_cg->gc_move, 0) && x
        && (RB_FLAGS(x) & (ROBIGO_FLAG_IMMORTAL | ROBIGO_FLAG_FROZEN)) != ROBIGO_FLAG_IMMORTAL)
        RB_EXTRA(x) |= RB_SEEN_BY_C;
    return x;
}

/* ---- the Rust helpers this file calls (registered via robigo_rtapi_set_rust_hooks) ----
 *
 * Passed as a single function-pointer table from `robigo-rtapi::init_process_symbols()`
 * so none of these internal helpers needs `#[no_mangle]` (preventing `rustc` from
 * exporting internal `robigo_rtapi_*` symbols in `robigo-libr`'s `cdylib`). */
struct robigo_rtapi_rust_hooks {
    void (*store)(SEXP x, SEXP *slot, SEXP v);
    void (*remember)(SEXP x);
    int (*is_shared)(SEXP x);
    void (*error)(const char *msg);
    void (*errorcall)(SEXP call, const char *msg);
    void (*type_error)(const char *fun, const char *what, SEXP x);
    void (*dataptr_type_error)(SEXP x);
    void (*index_error)(const char *fun, R_xlen_t i, R_xlen_t n);
    void (*set_index_error)(const char *fun, R_xlen_t i, R_xlen_t n);
    void (*charsxp_error)(SEXP v);
    void (*extptr_error)(const char *fun, SEXP x);
    void (*protect_error)(void);
    void (*unprotect_underflow)(int l);
    void (*reprotect_error)(PROTECT_INDEX i);
    void (*not_yet)(const char *what);
    void (*warning)(const char *msg);
    void (*warningcall)(SEXP call, const char *msg);
    void (*warningcall_immediate)(SEXP call, const char *msg);
    void (*print)(int to_stderr, const char *buf, size_t n);
    int (*warn_length)(void);
    R_xlen_t (*length_slow)(SEXP x);
    void *(*altvec_dataptr_or_null)(SEXP x);
    int (*altinteger_elt)(SEXP x, R_xlen_t i);
    double (*altreal_elt)(SEXP x, R_xlen_t i);
    int (*altlogical_elt)(SEXP x, R_xlen_t i);
    int (*altraw_elt)(SEXP x, R_xlen_t i);
    int (*altcomplex_elt)(SEXP x, R_xlen_t i, void *out);
    int (*altstring_set_elt)(SEXP x, R_xlen_t i, SEXP v);
    SEXP (*altlist_elt)(SEXP x, R_xlen_t i);
    int (*altlist_set_elt)(SEXP x, R_xlen_t i, SEXP v);
    int (*unwind_protect)(const void *fun, void *data, SEXP cont, SEXP *result);
    R_xlen_t (*alt_get_region)(SEXP x, R_xlen_t i, R_xlen_t n, void *buf);
    int (*alt_is_sorted)(SEXP x);
    int (*alt_no_na)(SEXP x);
    SEXP (*scalar_complex)(double r, double i);
    void (*check_interrupt)(void);
    SEXP (*get_attrib)(SEXP, SEXP);
    int (*as_integer)(SEXP);
    int (*as_logical)(SEXP);
    double (*as_real)(SEXP);
    bool (*as_bool)(SEXP);
    SEXP (*install)(const char *);
    SEXP (*mk_char_len_ce)(const char *, int, int);
    bool (*can_read)(struct robigo_cglobals *, SEXP, SEXP);
    bool (*interrupt_quiet)(struct robigo_cglobals *);
    SEXP (*find_symbol)(struct robigo_cglobals *, const char *);
    SEXP (*find_char)(struct robigo_cglobals *, const unsigned char *, size_t);
    SEXP (*alloc_vector_quiet)(struct robigo_cglobals *g, SEXPTYPE t, R_xlen_t n);
    SEXP (*alloc_vector)(SEXPTYPE t, R_xlen_t n);
    SEXP (*scalar_integer)(int x);
    SEXP (*scalar_real)(double x);
    SEXP (*scalar_logical)(struct robigo_cglobals *g, int x);
    SEXP (*printname)(SEXP x);
    SEXP (*env_frame)(SEXP env);
    void (*env_set_enclos)(SEXP env, SEXP enclos);
    SEXP (*try_catch)(void *tcd, SEXP conds, int fin);
    SEXP (*push_error_handler)(void *tcd);
    void (*set_handler_stack)(SEXP old);
    void (*note_dir_listed)(const char *name);
    int (*conn_write_formatted)(void *con, const char *ptr, size_t len);
    SEXP (*ge_xspline)(const void *args);
};

static struct robigo_rtapi_rust_hooks rtapi_hooks;

static __attribute__((cold, noreturn)) void robigo_rtapi_no_isolate(void)
{
    /* (robigo-rtcore's native.rs:no_isolate) */
    fputs("robigo: a C API function was called on a thread where no isolate runs C code\n", stderr);
    abort();
}

/* Dispatch through `rtapi_hooks`, aborting with the standard no-isolate
 * message if a C API entry point is called before `robigo_rtapi::install()`. */
#define RTAPI_HOOK(field) \
    (__builtin_expect(rtapi_hooks.field != NULL, 1) ? rtapi_hooks.field : (robigo_rtapi_no_isolate(), rtapi_hooks.field))

void robigo_rtapi_set_rust_hooks(const struct robigo_rtapi_rust_hooks *h)
{
    rtapi_hooks = *h;
}

static inline void robigo_rtapi_store(SEXP x, SEXP *slot, SEXP v) { RTAPI_HOOK(store)(x, slot, v); }
static inline void robigo_rtapi_remember(SEXP x) { RTAPI_HOOK(remember)(x); }
static inline int robigo_rtapi_is_shared(SEXP x) { return RTAPI_HOOK(is_shared)(x); }
static inline __attribute__((noreturn)) void robigo_rtapi_error(const char *msg) { RTAPI_HOOK(error)(msg); __builtin_unreachable(); }
static inline __attribute__((noreturn)) void robigo_rtapi_errorcall(SEXP call, const char *msg) { RTAPI_HOOK(errorcall)(call, msg); __builtin_unreachable(); }
static inline __attribute__((noreturn)) void robigo_rtapi_type_error(const char *fun, const char *what, SEXP x) { RTAPI_HOOK(type_error)(fun, what, x); __builtin_unreachable(); }
static inline __attribute__((noreturn)) void robigo_rtapi_dataptr_type_error(SEXP x) { RTAPI_HOOK(dataptr_type_error)(x); __builtin_unreachable(); }
static inline __attribute__((noreturn)) void robigo_rtapi_index_error(const char *fun, R_xlen_t i, R_xlen_t n) { RTAPI_HOOK(index_error)(fun, i, n); __builtin_unreachable(); }
static inline __attribute__((noreturn)) void robigo_rtapi_set_index_error(const char *fun, R_xlen_t i, R_xlen_t n) { RTAPI_HOOK(set_index_error)(fun, i, n); __builtin_unreachable(); }
static inline __attribute__((noreturn)) void robigo_rtapi_charsxp_error(SEXP v) { RTAPI_HOOK(charsxp_error)(v); __builtin_unreachable(); }
static inline __attribute__((noreturn)) void robigo_rtapi_extptr_error(const char *fun, SEXP x) { RTAPI_HOOK(extptr_error)(fun, x); __builtin_unreachable(); }
static inline __attribute__((noreturn)) void robigo_rtapi_protect_error(void) { RTAPI_HOOK(protect_error)(); __builtin_unreachable(); }
void Rf_begincontext(RCNTXT *, int, SEXP, SEXP, SEXP, SEXP, SEXP);
static inline void robigo_rtapi_unprotect_underflow(int l) { RTAPI_HOOK(unprotect_underflow)(l); }
static inline __attribute__((noreturn)) void robigo_rtapi_reprotect_error(PROTECT_INDEX i) { RTAPI_HOOK(reprotect_error)(i); __builtin_unreachable(); }
static inline __attribute__((noreturn)) void robigo_rtapi_not_yet(const char *what) { RTAPI_HOOK(not_yet)(what); __builtin_unreachable(); }

/* ROBIGO_LIBR_STUB_ABORT set and not empty, as R's start found it
 * (robigo_libr_stub_trap_init, from boot::begin on the thread that owns
 * the process environment, before R runs a package's code): a stub reads
 * this word, never the environment, as it may be called on a package's own
 * thread while R's runs Sys.setenv. */
static int stub_trap;
void robigo_libr_stub_trap_init(int on) {
    __atomic_store_n(&stub_trap, on != 0, __ATOMIC_RELAXED);
}

/* A libR stub was called (build.rs's libr_stubs.c): robigo_rtapi_not_yet's
 * error, naming the entry. On a thread where no isolate runs C code (a
 * thread of a package's own) no R error can be raised: the same message on
 * stderr, then an abort, as every export called there aborts. With
 * ROBIGO_LIBR_STUB_ABORT set and not empty when R started it aborts the
 * same way on R's thread too: a test of a host's workflow (crates/robigo-cli/
 * tests/embedding.rs) then fails at the first stub it reaches, also where
 * the host would catch the R error and go on. */
__attribute__((noreturn)) void robigo_libr_stub_called(const char *name) {
    if (__atomic_load_n(&stub_trap, __ATOMIC_RELAXED)) {
        fprintf(stderr, "robigo: libR stub '%s' called (ROBIGO_LIBR_STUB_ABORT)\n", name);
        fflush(stderr);
        abort();
    }
    if (robigo_cg == NULL || robigo_cg->isolate == NULL) {
        fprintf(stderr, "robigo: '%s' is not implemented yet (called on a thread where no isolate runs C code)\n",
                name);
        abort();
    }
    robigo_rtapi_not_yet(name);
}
static inline void robigo_rtapi_warning(const char *msg) { RTAPI_HOOK(warning)(msg); }
static inline void robigo_rtapi_warningcall(SEXP call, const char *msg) { RTAPI_HOOK(warningcall)(call, msg); }
static inline void robigo_rtapi_warningcall_immediate(SEXP call, const char *msg) { RTAPI_HOOK(warningcall_immediate)(call, msg); }
static inline void robigo_rtapi_print(int to_stderr, const char *buf, size_t n) { RTAPI_HOOK(print)(to_stderr, buf, n); }
static inline int robigo_rtapi_warn_length(void) { return RTAPI_HOOK(warn_length)(); }
static inline R_xlen_t robigo_rtapi_length_slow(SEXP x) { return RTAPI_HOOK(length_slow)(x); }
/* an ALTREP vector's Dataptr, Dataptr_or_null and Elt methods (altrep.rs) */
void *ALTVEC_DATAPTR(SEXP x);
const void *ALTVEC_DATAPTR_RO(SEXP x);
R_xlen_t ALTREP_LENGTH(SEXP x);
SEXP ALTSTRING_ELT(SEXP x, R_xlen_t i);
static inline void *robigo_rtapi_altvec_dataptr_or_null(SEXP x) { return RTAPI_HOOK(altvec_dataptr_or_null)(x); }
static inline int robigo_rtapi_altinteger_elt(SEXP x, R_xlen_t i) { return RTAPI_HOOK(altinteger_elt)(x, i); }
static inline double robigo_rtapi_altreal_elt(SEXP x, R_xlen_t i) { return RTAPI_HOOK(altreal_elt)(x, i); }
static inline int robigo_rtapi_altlogical_elt(SEXP x, R_xlen_t i) { return RTAPI_HOOK(altlogical_elt)(x, i); }
static inline int robigo_rtapi_altraw_elt(SEXP x, R_xlen_t i) { return RTAPI_HOOK(altraw_elt)(x, i); }
static inline int robigo_rtapi_altcomplex_elt(SEXP x, R_xlen_t i, void *out) { return RTAPI_HOOK(altcomplex_elt)(x, i, out); }
static inline int robigo_rtapi_altstring_set_elt(SEXP x, R_xlen_t i, SEXP v) { return RTAPI_HOOK(altstring_set_elt)(x, i, v); }
static inline SEXP robigo_rtapi_altlist_elt(SEXP x, R_xlen_t i) { return RTAPI_HOOK(altlist_elt)(x, i); }
static inline int robigo_rtapi_altlist_set_elt(SEXP x, R_xlen_t i, SEXP v) { return RTAPI_HOOK(altlist_set_elt)(x, i, v); }
static inline int robigo_rtapi_unwind_protect(SEXP (*fun)(void *), void *data, SEXP cont, SEXP *result) { return RTAPI_HOOK(unwind_protect)((const void *)fun, data, cont, result); }
/* an ALTREP vector's Get_region, Is_sorted and No_NA (altregion.rs) */
static inline R_xlen_t robigo_rtapi_alt_get_region(SEXP x, R_xlen_t i, R_xlen_t n, void *buf) { return RTAPI_HOOK(alt_get_region)(x, i, n, buf); }
static inline int robigo_rtapi_alt_is_sorted(SEXP x) { return RTAPI_HOOK(alt_is_sorted)(x); }
static inline int robigo_rtapi_alt_no_na(SEXP x) { return RTAPI_HOOK(alt_no_na)(x); }
#ifndef R_INTERNALS_H_
/* never returns: the exit `cont` owns continues (unwind.rs) */
__attribute__((noreturn)) void R_ContinueUnwind(SEXP cont);
SEXP R_MakeUnwindCont(void);
SEXP Rf_mkString(const char *s);
SEXP Rf_allocVector(SEXPTYPE type, R_xlen_t n);
SEXP R_tryCatch(SEXP (*body)(void *), void *bdata, SEXP conds, SEXP (*handler)(SEXP, void *), void *hdata,
                void (*finally)(void *), void *fdata);
SEXP (CDDR)(SEXP e);
SEXP Rf_cons(SEXP car, SEXP cdr);
SEXP Rf_ScalarInteger(int x);
int *(INTEGER)(SEXP x);
SEXP (CAR)(SEXP e);
SEXP (CDR)(SEXP e);
SEXP (TAG)(SEXP e);
SEXP (SETCAR)(SEXP x, SEXP y);
void (SET_TAG)(SEXP x, SEXP v);
SEXP (VECTOR_ELT)(SEXP x, R_xlen_t i);
SEXP (SET_VECTOR_ELT)(SEXP x, R_xlen_t i, SEXP v);
R_xlen_t (XLENGTH)(SEXP x);
SEXP Rf_list5(SEXP s, SEXP t, SEXP u, SEXP v, SEXP w);
SEXP Rf_lcons(SEXP car, SEXP cdr);
SEXP Rf_installTrChar(SEXP x);
Rboolean Rf_isDataFrame(SEXP s);
Rboolean Rf_isInteger(SEXP s);
int Rf_nrows(SEXP s);
int Rf_ncols(SEXP s);
#define R_RowNamesSymbol (robigo_cg->R_RowNamesSymbol)
#define R_DimSymbol (robigo_cg->R_DimSymbol)
extern double R_NaReal;
#define NA_INTEGER INT_MIN
char *R_alloc(size_t nelem, int eltsize);
void *vmaxget(void);
void vmaxset(const void *);
typedef struct R_allocator R_allocator_t;
#endif
static inline SEXP robigo_rtapi_scalar_complex(double r, double i) { return RTAPI_HOOK(scalar_complex)(r, i); }
/* allocVector's two paths (memory.rs). The quiet leaf has no machine
 * entry and returns null when it cannot make the vector (no native entry
 * runs C, a collection due, the moving debug collector or ROBIGO_RETRY_TORTURE on, not a small
 * vector, no free slot); the export then makes it, collecting first when
 * one is due, and reports a bad type or length. Note: callers only reach
 * `alloc_vector_quiet` and `scalar_logical` after verifying `robigo_cg != NULL`,
 * which guarantees `robigo_rtapi::install()` already populated `rtapi_hooks`. */
static inline SEXP robigo_rtapi_alloc_vector_quiet(struct robigo_cglobals *g, SEXPTYPE t, R_xlen_t n) { return rtapi_hooks.alloc_vector_quiet(g, t, n); }
static inline SEXP robigo_rtapi_alloc_vector(SEXPTYPE t, R_xlen_t n) { return RTAPI_HOOK(alloc_vector)(t, n); }
static inline SEXP robigo_rtapi_scalar_integer(int x) { return RTAPI_HOOK(scalar_integer)(x); }
static inline SEXP robigo_rtapi_scalar_real(double x) { return RTAPI_HOOK(scalar_real)(x); }
static inline SEXP robigo_rtapi_scalar_logical(struct robigo_cglobals *g, int x) { return rtapi_hooks.scalar_logical(g, x); }

/* ---- types and lengths --------------------------------------------- */

int (TYPEOF)(SEXP x)
{
    return RB_TYPE(x);
}

static inline int is_vector_type(int t)
{
    switch (t) {
    case LGLSXP: case INTSXP: case REALSXP: case CPLXSXP: case STRSXP: case VECSXP: case EXPRSXP:
    case RAWSXP: case CHARSXP: case WEAKREFSXP:
        return 1;
    default:
        return 0;
    }
}

/* Inline non-allocating compact integer and real sequences
 * (AltrepStorage::CompactSeq, decoupled from OWN_ALTREP class ownership,
 * #1273): read here as GNU R's altclasses.c methods read them, without
 * reading the class object or calling into Rust. data1 (CAR) is the info, a
 * standard REALSXP of (length, first, increment); data2 (CDR) R_NilValue or
 * the expanded vector. Any other runtime-owned ALTREP (such as
 * DeferredString) has a different storage discriminator and routes through
 * the rooted Rust ALTREP path instead. */
static inline int own_seq(SEXP x)
{
    return RB_IS_ALTREP(x) && RB_IS_COMPACT_SEQ_EXTRA(x);
}

/* Runtime-owned ALTREP (CompactIntseq, CompactRealseq, DeferredString):
 * data2 (CDR) holds either R_NilValue (unexpanded) or the already-materialized
 * standard vector. Reading an already-materialized expansion touches neither
 * TLS nor GC, so read-only accessors work safely from OpenMP worker threads. */
static inline int own_altrep(SEXP x)
{
    return RB_IS_ALTREP(x) && ((RB_EXTRA(x) & RB_OWN_ALTREP) != 0);
}

static inline SEXP own_expanded(SEXP x)
{
    if (!own_altrep(x))
        return NULL;
    SEXP ex = RB_WORD(x, RB_OFF_CDR);
    return RB_TYPE(ex) != NILSXP ? ex : NULL;
}

static inline const double *own_seq_info(SEXP x)
{
    return (const double *) ((char *) RB_WORD(x, RB_OFF_CAR) + ROBIGO_VEC_OFF_DATA);
}

/* GNU R's bounds check lets i == XLENGTH(x) through (check_bounds_elt),
 * where compact_*_Elt computes the formula one step past the end, or reads
 * past an expansion's end; here that element is the formula's either way */
/* R: altclasses.c:compact_intseq_Elt */
static inline int own_intseq_elt(SEXP x, R_xlen_t i)
{
    const double *info = own_seq_info(x);
    SEXP ex = RB_WORD(x, RB_OFF_CDR);
    if (RB_TYPE(ex) != NILSXP && i < (R_xlen_t) info[RB_SEQ_LEN])
        return ((const int *) RB_DATA(ex))[i];
    return (int) ((long long) (int) info[RB_SEQ_FIRST] + (long long) (int) info[RB_SEQ_INC] * i);
}

/* R: altclasses.c:compact_realseq_Elt */
static inline double own_realseq_elt(SEXP x, R_xlen_t i)
{
    const double *info = own_seq_info(x);
    SEXP ex = RB_WORD(x, RB_OFF_CDR);
    if (RB_TYPE(ex) != NILSXP && i < (R_xlen_t) info[RB_SEQ_LEN])
        return ((const double *) RB_DATA(ex))[i];
    return info[RB_SEQ_FIRST] + info[RB_SEQ_INC] * (double) i;
}

/* Non-compact-sequence length fallback: handles already-materialized
 * runtime-owned ALTREPs (e.g. DeferredString) without touching TLS/isolate,
 * and falls back to Rust for unmaterialized ALTREPs / non-vectors. Kept out
 * of line so `xlength`'s hot compact-sequence path adds zero instructions. */
static __attribute__((noinline, cold)) R_xlen_t xlength_non_seq(SEXP x)
{
    SEXP ex = own_expanded(x);
    if (ex != NULL)
        return RB_LEN(ex);
    return robigo_rtapi_length_slow(x);
}

/* LENGTH of a vector (GNU R's CHK2 accepts vectors only); a compact
 * sequence's is its info's (R: altclasses.c:compact_intseq_Length), and an
 * already-materialized own ALTREP's is its expansion's length. */
static inline R_xlen_t xlength(SEXP x)
{
    if (!is_vector_type(RB_TYPE(x)) || RB_IS_ALTREP(x))
        return own_seq(x) ? (R_xlen_t) own_seq_info(x)[RB_SEQ_LEN] : xlength_non_seq(x);
    return RB_LEN(x);
}

R_xlen_t (XLENGTH)(SEXP x)
{
    return xlength(x);
}

int (LENGTH)(SEXP x)
{
    if (x == R_NilValue)
        return 0;
    if (!is_vector_type(RB_TYPE(x)) || RB_IS_ALTREP(x))
        return (int) (own_seq(x) ? (R_xlen_t) own_seq_info(x)[RB_SEQ_LEN] : xlength_non_seq(x));
    return (int) RB_LEN(x);
}

int (IS_LONG_VEC)(SEXP x)
{
    return XLENGTH(x) > INT_MAX;
}

R_xlen_t Rf_XLENGTH(SEXP x)
{
    return XLENGTH(x);
}

/* R_len_t length(SEXP) (Rinlinedfuns.h): vectors, pairlists by walking,
 * environments and package ALTREP objects in Rust, 1 for anything else */
int Rf_length(SEXP s)
{
    int t = RB_TYPE(s);
    if (t == NILSXP)
        return 0;
    if (is_vector_type(t) && !RB_IS_ALTREP(s))
        return (int) RB_LEN(s);
    switch (t) {
    case LISTSXP: case LANGSXP: case DOTSXP: {
        int i = 0;
        while (s != NULL && s != R_NilValue) {
            i++;
            s = RB_WORD(s, RB_OFF_CDR);
        }
        return i;
    }
    case ENVSXP:
        return (int) robigo_rtapi_length_slow(s);
    default:
        if (is_vector_type(t))
            return (int) (own_seq(s) ? (R_xlen_t) own_seq_info(s)[RB_SEQ_LEN] : xlength_non_seq(s));
        return 1;
    }
}

R_xlen_t Rf_xlength(SEXP s)
{
    int t = RB_TYPE(s);
    if (is_vector_type(t) && !RB_IS_ALTREP(s))
        return RB_LEN(s);
    if (t == LISTSXP || t == LANGSXP || t == DOTSXP || t == NILSXP || t == ENVSXP)
        return Rf_length(s);
    if (is_vector_type(t))
        return own_seq(s) ? (R_xlen_t) own_seq_info(s)[RB_SEQ_LEN] : xlength_non_seq(s);
    return 1;
}

SEXP (ATTRIB)(SEXP x)
{
    if (RB_TYPE(x) == CHARSXP)
        return R_NilValue;
    return seen(RB_WORD(x, RB_OFF_ATTRIB));
}

int (OBJECT)(SEXP x)
{
    return RB_FLAGS(x) & RB_OBJECT;
}

void (SET_OBJECT)(SEXP x, int v)
{
    int on = (v != 0);
    if (((RB_FLAGS(x) & RB_OBJECT) != 0) == on)
        return;
    if ((RB_FLAGS(x) & ROBIGO_FLAG_IMMORTAL) && robigo_rtapi_is_shared(x))
        robigo_rtapi_error("cannot call 'SET_OBJECT' on a shared immutable object");
    if (on)
        RB_FLAGS_MUT(x) |= RB_OBJECT;
    else
        RB_FLAGS_MUT(x) &= (unsigned char) ~RB_OBJECT;
}

int (IS_S4_OBJECT)(SEXP x)
{
    return (RB_GP(x) & ROBIGO_GP_S4) != 0;
}

void (SET_S4_OBJECT)(SEXP x)
{
    if ((RB_GP(x) & ROBIGO_GP_S4) != 0)
        return;
    if ((RB_FLAGS(x) & ROBIGO_FLAG_IMMORTAL) && robigo_rtapi_is_shared(x))
        robigo_rtapi_error("cannot call 'SET_S4_OBJECT' on a shared immutable object");
    RB_GP(x) |= (unsigned short) ROBIGO_GP_S4;
}

void (UNSET_S4_OBJECT)(SEXP x)
{
    if ((RB_GP(x) & ROBIGO_GP_S4) == 0)
        return;
    if ((RB_FLAGS(x) & ROBIGO_FLAG_IMMORTAL) && robigo_rtapi_is_shared(x))
        robigo_rtapi_error("cannot call 'UNSET_S4_OBJECT' on a shared immutable object");
    RB_GP(x) &= (unsigned short) ~ROBIGO_GP_S4;
}

int (NO_REFERENCES)(SEXP x)
{
    return RB_REFCNT(x) == 0;
}

int (MAYBE_SHARED)(SEXP x)
{
    return RB_REFCNT(x) > 1;
}

void (MARK_NOT_MUTABLE)(SEXP x)
{
    if (RB_REFCNT(x) != UINT16_MAX)
        RB_REFCNT(x) = UINT16_MAX;
}

int (ANY_ATTRIB)(SEXP x)
{
    return RB_TYPE(x) != CHARSXP && RB_WORD(x, RB_OFF_ATTRIB) != R_NilValue;
}

/* R: memory.c:SET_ATTRIB */
void (SET_ATTRIB)(SEXP x, SEXP v)
{
    if (v != R_NilValue && RB_TYPE(v) != LISTSXP)
        robigo_rtapi_error("value of 'SET_ATTRIB' must be a pairlist or NULL");
    if (RB_TYPE(x) == CHARSXP)
        robigo_rtapi_error("cannot set attribute on a 'CHARSXP'");
    if (x == R_NilValue)
        robigo_rtapi_error("attempt to set an attribute on NULL");
    robigo_rtapi_store(x, &RB_WORD(x, RB_OFF_ATTRIB), v);
}

/* R: memory.c:CLEAR_ATTRIB */
void (CLEAR_ATTRIB)(SEXP x)
{
    if (RB_TYPE(x) != CHARSXP)
        robigo_rtapi_store(x, &RB_WORD(x, RB_OFF_ATTRIB), R_NilValue);
    SET_OBJECT(x, 0);
    UNSET_S4_OBJECT(x);
}

/* Quiet leaves never collect, call out or exit. The Rust probes check the
 * open native segment and isolate health. Every other path runs the full
 * machine entry, including calls made without an attached isolate. */
void R_CheckUserInterrupt(void)
{
    struct robigo_cglobals *g = robigo_cg;
    if (g->isolate && rtapi_hooks.interrupt_quiet(g))
        return;
    RTAPI_HOOK(check_interrupt)();
}

/* R: names.c:install, envir.c:mkCharLenCE */
SEXP Rf_install(const char *name)
{
    struct robigo_cglobals *g = robigo_cg;
    if (g->isolate && name && *name) {
        SEXP x = rtapi_hooks.find_symbol(g, name);
        if (x)
            return seen(x);
    }
    return RTAPI_HOOK(install)(name);
}

SEXP Rf_mkCharLenCE(const char *name, int len, cetype_t enc)
{
    struct robigo_cglobals *g = robigo_cg;
    if (g->isolate && name && len >= 0 && (unsigned) enc <= CE_BYTES) {
        SEXP x = rtapi_hooks.find_char(g, (const unsigned char *) name, (size_t) len);
        if (x)
            return seen(x);
    }
    return RTAPI_HOOK(mk_char_len_ce)(name, len, enc);
}

/* R: attrib.c:getAttrib, getAttrib0. Read the actual list even after C
 * changed it. A dim may come AFTER names, so finish the scan for names. */
SEXP Rf_getAttrib(SEXP x, SEXP name)
{
    struct robigo_cglobals *g = robigo_cg;
    if (!g->isolate || !x || !name || name == R_RowNamesSymbol || !rtapi_hooks.can_read(g, x, name)
        || RB_TYPE(name) != SYMSXP || RB_TYPE(x) == CHARSXP || RB_IS_ALTREP(x))
        goto slow;
    bool names = name == R_NamesSymbol;
    if (names && (RB_TYPE(x) == LISTSXP || RB_TYPE(x) == LANGSXP || RB_TYPE(x) == DOTSXP))
        goto slow;
    seen(x);
    seen(name);
    SEXP result = NULL;
    for (SEXP a = RB_WORD(x, RB_OFF_ATTRIB); a != R_NilValue; a = RB_WORD(a, RB_OFF_CDR)) {
        if (RB_TYPE(a) != LISTSXP)
            goto slow;
        SEXP tag = RB_WORD(a, RB_OFF_TAG);
        if (names && tag == R_DimSymbol)
            goto slow;
        if (tag == name && !result) {
            result = RB_WORD(a, RB_OFF_CAR);
            if (!names)
                break;
        }
    }
    return result ? seen(result) : R_NilValue;
slow:
    return RTAPI_HOOK(get_attrib)(x, name);
}

/* R: coerce.c:asInteger, asReal, asLogical2, asBool. Test the type
 * before reading a vector length. ALTREP access can reenter R. */
static inline bool plain_scalar_input(SEXP x, bool allow_real)
{
    struct robigo_cglobals *g = robigo_cg;
    if (!g->isolate || !x || !rtapi_hooks.can_read(g, x, NULL))
        return false;
    seen(x);
    int t = RB_TYPE(x);
    return (t == INTSXP || t == LGLSXP || (allow_real && t == REALSXP))
        && !RB_IS_ALTREP(x) && RB_LEN(x) > 0;
}

int Rf_asInteger(SEXP x)
{
    if (plain_scalar_input(x, false))
        return *(const int *) RB_DATA(x);
    return RTAPI_HOOK(as_integer)(x);
}

double Rf_asReal(SEXP x)
{
    if (plain_scalar_input(x, true)) {
        if (RB_TYPE(x) == REALSXP)
            return *(const double *) RB_DATA(x);
        int i = *(const int *) RB_DATA(x);
        return i == NA_INTEGER ? R_NaReal : (double) i;
    }
    return RTAPI_HOOK(as_real)(x);
}

int Rf_asLogical(SEXP x)
{
    if (plain_scalar_input(x, false)) {
        int i = *(const int *) RB_DATA(x);
        return RB_TYPE(x) == LGLSXP || i == NA_INTEGER ? i : i != 0;
    }
    return RTAPI_HOOK(as_logical)(x);
}

bool Rf_asBool(SEXP x)
{
    if (plain_scalar_input(x, false) && RB_LEN(x) == 1) {
        int i = *(const int *) RB_DATA(x);
        if (i != NA_INTEGER)
            return i != 0;
    }
    return RTAPI_HOOK(as_bool)(x);
}

/* ---- allocation ----------------------------------------------------- */

/* allocVector(type, length): a small vector straight from the heap when its
 * export would neither collect nor fail (no safepoint due, the moving debug
 * collector off, a free slot in the current block below the trigger:
 * robigo_rtapi_alloc_vector_quiet, a leaf), as GNU R's allocVector3 takes a
 * node of its page's free list; else the export, which collects first when
 * a collection is due (#1191). Both allocate the same vector. */
/* R: memory.c:allocVector3 */
/* `robigo_cg` is never NULL (initialized to `&robigo_cg_fallback` on Unix,
 * returned non-NULL by `robigo_rtcore_cg()` on Windows), so checking
 * `g->isolate != NULL` alone distinguishes an attached isolate from the
 * fallback block without extra hot-path instructions. */
SEXP Rf_allocVector(SEXPTYPE t, R_xlen_t n)
{
    struct robigo_cglobals *g = robigo_cg;
    if (__builtin_expect(g->isolate != NULL, 1)) {
        SEXP x = robigo_rtapi_alloc_vector_quiet(g, t, n);
        if (__builtin_expect(x != NULL, 1))
            return x;
    }
    return robigo_rtapi_alloc_vector(t, n);
}

/* R: Rinlinedfuns.h:ScalarInteger */
SEXP Rf_ScalarInteger(int v)
{
    struct robigo_cglobals *g = robigo_cg;
    if (__builtin_expect(g->isolate != NULL, 1)) {
        SEXP x = robigo_rtapi_alloc_vector_quiet(g, INTSXP, 1);
        if (__builtin_expect(x != NULL, 1)) {
            ((int *) RB_DATA(x))[0] = v;
            return x;
        }
    }
    return robigo_rtapi_scalar_integer(v);
}

/* GNU R's shared R_TrueValue, R_FalseValue or R_LogicalNAValue: a leaf */
/* R: Rinlinedfuns.h:ScalarLogical */
SEXP Rf_ScalarLogical(int v)
{
    struct robigo_cglobals *g = robigo_cg;
    if (__builtin_expect(g->isolate == NULL, 0))
        robigo_rtapi_no_isolate();
    return robigo_rtapi_scalar_logical(g, v);
}

/* R: Rinlinedfuns.h:ScalarReal */
SEXP Rf_ScalarReal(double v)
{
    struct robigo_cglobals *g = robigo_cg;
    if (__builtin_expect(g->isolate != NULL, 1)) {
        SEXP x = robigo_rtapi_alloc_vector_quiet(g, REALSXP, 1);
        if (__builtin_expect(x != NULL, 1)) {
            ((double *) RB_DATA(x))[0] = v;
            return x;
        }
    }
    return robigo_rtapi_scalar_real(v);
}

/* ---- vectors ------------------------------------------------------- */

/* GNU R builds memory.c with CATCH_ZERO_LENGTH_ACCESS (Rinlinedfuns.h): a
 * zero-length vector's data pointer is (void *) 1, so that reading or
 * writing it faults rather than touching memory (CHKZLN) */
static inline void *dataptr(SEXP x)
{
    if (RB_IS_ALTREP(x)) {
        if (own_seq(x)) {
            SEXP ex = RB_WORD(x, RB_OFF_CDR);
            if (RB_TYPE(ex) != NILSXP) {
                seen(ex);
                return RB_LEN(ex) == 0 ? (void *) 1 : RB_DATA(ex);
            }
        }
        return ALTVEC_DATAPTR(x);
    }
    if (RB_LEN(x) == 0)
        return (void *) 1;
    /* Writable C pointer invalidates wrap_meta sorted/no_na bits (extra::vector::SORT_META_MASK). */
    if (RB_EXTRA(x) & 0x1e00u)
        RB_EXTRA(x) &= (uint16_t) ~0x1e00u;
    return RB_DATA(x);
}

static inline const void *dataptr_ro(SEXP x)
{
    if (RB_IS_ALTREP(x)) {
        SEXP ex = own_expanded(x);
        if (ex != NULL) {
            seen(ex);
            return RB_LEN(ex) == 0 ? (const void *) 1 : RB_DATA(ex);
        }
        return ALTVEC_DATAPTR_RO(x);
    }
    if (RB_LEN(x) == 0)
        return (const void *) 1;
    return RB_DATA(x);
}

/* CHKVEC (Rinlinedfuns.h, STRICT_TYPECHECK) */
static inline void chkvec(SEXP x)
{
    switch (RB_TYPE(x)) {
    case CHARSXP: case LGLSXP: case INTSXP: case REALSXP: case CPLXSXP: case STRSXP: case VECSXP:
    case EXPRSXP: case RAWSXP: case WEAKREFSXP:
        break;
    default:
        robigo_rtapi_dataptr_type_error(x);
    }
}

/* Under ROBIGO_GC_MOVE, the elements of a payload of objects `p` that C now
 * holds (a character vector's, a list's, an expression vector's or a weak
 * reference's: its key, value and finalizer; its fourth slot, GNU R's link
 * to the next weak reference, robigo-rt leaves R_NilValue, keeping the
 * queue apart): C may read one straight
 * out of it (DATAPTR_RO(x)[i], not VECTOR_ELT) and keep it, so each is marked
 * as an object handed to C (seen), which the debug collector leaves in
 * place (#1073). The mark keeps an object where it is; it does not make a
 * weak reference's edges strong. O(n) at every call, in the moving modes
 * only: a mark made once would miss an element stored after it. */
static inline const void *seen_payload(SEXP x, const void *p)
{
    if (__builtin_expect(robigo_cg->gc_move, 0)
        && (RB_TYPE(x) == STRSXP || RB_TYPE(x) == VECSXP || RB_TYPE(x) == EXPRSXP
            || RB_TYPE(x) == WEAKREFSXP)) {
        /* (an ALTREP's DATAPTR_OR_NULL may be NULL: no payload) */
        if (p) {
            R_xlen_t n = XLENGTH(x);
            for (R_xlen_t i = 0; i < n; i++)
                seen(((const SEXP *) p)[i]);
        }
    }
    return p;
}

void *(DATAPTR)(SEXP x)
{
    chkvec(x);
    if (!RB_IS_ALTREP(x) && RB_TYPE(x) == CHARSXP)
        return RB_DATA(x); /* (a CHARSXP's trailing zero byte) */
    /* a vector of objects whose payload C now holds: C may write its
     * elements without the barrier (robigo-heap's freeze.rs). An ordinary
     * one (a weak reference's slots too) is marked C's (sticky), so a
     * later freeze leaves it out; a frozen
     * one not yet logged is a root from now on, traced at every
     * collection (Sol S1). Not for an empty one: C gets dataptr's
     * (void *) 1 and can write nothing (an ALTREP's length is its class's,
     * so it is marked whatever its header says) */
    if ((RB_TYPE(x) == STRSXP || RB_TYPE(x) == VECSXP || RB_TYPE(x) == EXPRSXP
         || RB_TYPE(x) == WEAKREFSXP)
        && (RB_IS_ALTREP(x) || RB_LEN(x) != 0)) {
        if (!(RB_FLAGS(x) & ROBIGO_FLAG_IMMORTAL)) {
            RB_EXTRA(x) |= RB_SEEN_BY_C;
            if ((RB_FLAGS(x) & ROBIGO_FLAG_BARRIER) && RB_TYPE(x) != WEAKREFSXP)
                robigo_rtapi_remember(x);
        }
        /* (not a weak reference: a root traced at every collection would
         * hold its key strongly) */
        else if ((RB_FLAGS(x) & (ROBIGO_FLAG_BARRIER | ROBIGO_FLAG_FROZEN)) && RB_TYPE(x) != WEAKREFSXP)
            robigo_rtapi_remember(x);
    }
    return (void *) seen_payload(x, dataptr(x));
}

const void *(DATAPTR_RO)(SEXP x)
{
    chkvec(x);
    if (RB_IS_ALTREP(x)) {
        SEXP ex = own_expanded(x);
        if (ex != NULL) {
            seen(ex);
            return seen_payload(x, RB_DATA(ex));
        }
        return seen_payload(x, ALTVEC_DATAPTR_RO(x));
    }
    return seen_payload(x, RB_DATA(x));
}

const void *(DATAPTR_OR_NULL)(SEXP x)
{
    chkvec(x);
    if (RB_IS_ALTREP(x)) {
        if (own_altrep(x)) {
            SEXP ex = RB_WORD(x, RB_OFF_CDR);
            if (RB_TYPE(ex) == NILSXP)
                return NULL;
            seen(ex);
            return seen_payload(x, RB_DATA(ex));
        }
        return seen_payload(x, robigo_rtapi_altvec_dataptr_or_null(x));
    }
    return seen_payload(x, RB_DATA(x));
}

/* CHECK_BOUNDS_ELT: GNU R's test is i > XLENGTH(x) (inline here: the
 * exported XLENGTH is not, under -fPIC) */
static inline void check_bounds_elt(SEXP x, R_xlen_t i)
{
    if (i < 0 || i > xlength(x))
        robigo_rtapi_error("subscript out of bounds");
}

int (INTEGER_ELT)(SEXP x, R_xlen_t i)
{
    if (RB_TYPE(x) != INTSXP && RB_TYPE(x) != LGLSXP)
        robigo_rtapi_error("bad INTSXP vector");
    check_bounds_elt(x, i);
    if (!RB_IS_ALTREP(x))
        return ((int *) RB_DATA(x))[i];
    return RB_IS_COMPACT_SEQ_EXTRA(x) ? own_intseq_elt(x, i) : robigo_rtapi_altinteger_elt(x, i);
}

double (REAL_ELT)(SEXP x, R_xlen_t i)
{
    if (RB_TYPE(x) != REALSXP)
        robigo_rtapi_error("bad REALSXP vector");
    check_bounds_elt(x, i);
    if (!RB_IS_ALTREP(x))
        return ((double *) RB_DATA(x))[i];
    return RB_IS_COMPACT_SEQ_EXTRA(x) ? own_realseq_elt(x, i) : robigo_rtapi_altreal_elt(x, i);
}

int (LOGICAL_ELT)(SEXP x, R_xlen_t i)
{
    if (RB_TYPE(x) != LGLSXP)
        robigo_rtapi_error("bad LGLSXP vector");
    check_bounds_elt(x, i);
    if (RB_IS_ALTREP(x))
        return robigo_rtapi_altlogical_elt(x, i);
    return ((int *) RB_DATA(x))[i];
}

Rbyte (RAW_ELT)(SEXP x, R_xlen_t i)
{
    if (RB_TYPE(x) != RAWSXP)
        robigo_rtapi_error("bad RAWSXP vector");
    check_bounds_elt(x, i);
    if (RB_IS_ALTREP(x))
        return (Rbyte) robigo_rtapi_altraw_elt(x, i);
    return ((Rbyte *) RB_DATA(x))[i];
}

Rcomplex (COMPLEX_ELT)(SEXP x, R_xlen_t i)
{
    if (RB_TYPE(x) != CPLXSXP)
        robigo_rtapi_error("bad CPLXSXP vector");
    check_bounds_elt(x, i);
    if (RB_IS_ALTREP(x)) {
        Rcomplex out;
        robigo_rtapi_altcomplex_elt(x, i, &out);
        return out;
    }
    return ((Rcomplex *) RB_DATA(x))[i];
}

void (SET_LOGICAL_ELT)(SEXP x, R_xlen_t i, int v)
{
    if (RB_TYPE(x) != LGLSXP)
        robigo_rtapi_error("bad LGLSXP vector");
    check_bounds_elt(x, i);
    if (!RB_IS_ALTREP(x) && (RB_EXTRA(x) & 0x1e00u))
        RB_EXTRA(x) &= (uint16_t) ~0x1e00u;
    ((int *) (RB_IS_ALTREP(x) ? DATAPTR(x) : RB_DATA(x)))[i] = v;
}

void (SET_INTEGER_ELT)(SEXP x, R_xlen_t i, int v)
{
    if (RB_TYPE(x) != INTSXP && RB_TYPE(x) != LGLSXP)
        robigo_rtapi_error("bad INTSXP vector");
    check_bounds_elt(x, i);
    if (!RB_IS_ALTREP(x) && (RB_EXTRA(x) & 0x1e00u))
        RB_EXTRA(x) &= (uint16_t) ~0x1e00u;
    ((int *) (RB_IS_ALTREP(x) ? DATAPTR(x) : RB_DATA(x)))[i] = v;
}

void (SET_REAL_ELT)(SEXP x, R_xlen_t i, double v)
{
    if (RB_TYPE(x) != REALSXP)
        robigo_rtapi_error("bad REALSXP vector");
    check_bounds_elt(x, i);
    if (!RB_IS_ALTREP(x) && (RB_EXTRA(x) & 0x1e00u))
        RB_EXTRA(x) &= (uint16_t) ~0x1e00u;
    ((double *) (RB_IS_ALTREP(x) ? DATAPTR(x) : RB_DATA(x)))[i] = v;
}

void (SET_COMPLEX_ELT)(SEXP x, R_xlen_t i, Rcomplex v)
{
    if (RB_TYPE(x) != CPLXSXP)
        robigo_rtapi_error("bad CPLXSXP vector");
    check_bounds_elt(x, i);
    ((Rcomplex *) (RB_IS_ALTREP(x) ? DATAPTR(x) : RB_DATA(x)))[i] = v;
}

void (SET_RAW_ELT)(SEXP x, R_xlen_t i, Rbyte v)
{
    if (RB_TYPE(x) != RAWSXP)
        robigo_rtapi_error("bad RAWSXP vector");
    check_bounds_elt(x, i);
    ((Rbyte *) (RB_IS_ALTREP(x) ? DATAPTR(x) : RB_DATA(x)))[i] = v;
}

const SEXP *(STRING_PTR_RO)(SEXP x)
{
    if (RB_TYPE(x) != STRSXP)
        robigo_rtapi_type_error("STRING_PTR_RO", "character", x);
    if (!RB_IS_ALTREP(x) && RB_LEN(x) == 0)
        return (const SEXP *) 1;
    if (RB_IS_ALTREP(x)) {
        SEXP ex = own_expanded(x);
        if (ex != NULL) {
            if (RB_LEN(ex) == 0)
                return (const SEXP *) 1;
            seen(ex);
            return (const SEXP *) seen_payload(x, RB_DATA(ex));
        }
    }
    return (const SEXP *) DATAPTR_RO(x);
}

const SEXP *(VECTOR_PTR_RO)(SEXP x)
{
    if (RB_TYPE(x) != VECSXP)
        robigo_rtapi_type_error("VECTOR_PTR_RO", "list", x);
    if (!RB_IS_ALTREP(x) && RB_LEN(x) == 0)
        return (const SEXP *) 1;
    return (const SEXP *) DATAPTR_RO(x);
}

const int *(LOGICAL_OR_NULL)(SEXP x)
{
    if (RB_TYPE(x) != LGLSXP)
        robigo_rtapi_type_error("LOGICAL_OR_NULL", "logical", x);
    return (const int *) DATAPTR_OR_NULL(x);
}

const int *(INTEGER_OR_NULL)(SEXP x)
{
    if (RB_TYPE(x) != INTSXP && RB_TYPE(x) != LGLSXP)
        robigo_rtapi_type_error("INTEGER_OR_NULL", "integer", x);
    return (const int *) DATAPTR_OR_NULL(x);
}

const double *(REAL_OR_NULL)(SEXP x)
{
    if (RB_TYPE(x) != REALSXP)
        robigo_rtapi_type_error("REAL_OR_NULL", "numeric", x);
    return (const double *) DATAPTR_OR_NULL(x);
}

const Rcomplex *(COMPLEX_OR_NULL)(SEXP x)
{
    if (RB_TYPE(x) != CPLXSXP)
        robigo_rtapi_type_error("COMPLEX_OR_NULL", "complex", x);
    return (const Rcomplex *) DATAPTR_OR_NULL(x);
}

const Rbyte *(RAW_OR_NULL)(SEXP x)
{
    if (RB_TYPE(x) != RAWSXP)
        robigo_rtapi_type_error("RAW_OR_NULL", "raw", x);
    return (const Rbyte *) DATAPTR_OR_NULL(x);
}

/* A region of one of robigo's own compact sequences that is not expanded
 * (an expanded one's data is read as a standard vector's), read through
 * own_seq's info as altclasses.c's Get_region methods read theirs, here in
 * C (the isolate is entered once, by DATAPTR_OR_NULL, not again for the
 * region): 1 and *ncopy set, or 0 for an increment other than
 * +-1, whose error robigo_rtapi_alt_get_region raises. The loop is GNU R's
 * (n1 + k + i, left to right), not own_*seq_elt's formula, so a real
 * sequence's rounding is altclasses.c's.
 * R: altclasses.c:compact_intseq_Get_region, compact_realseq_Get_region */
#define OWN_REGION(NAME, T, N1)                                           \
    static inline int NAME(SEXP sx, R_xlen_t i, R_xlen_t n, T *buf, R_xlen_t *ncopy) \
    {                                                                     \
        const double *info = own_seq_info(sx);                            \
        double inc = info[RB_SEQ_INC];                                    \
        if (inc != 1 && inc != -1)                                        \
            return 0;                                                     \
        R_xlen_t size = (R_xlen_t) info[RB_SEQ_LEN];                      \
        N1 n1 = (N1) info[RB_SEQ_FIRST];                                  \
        R_xlen_t m = size - i > n ? n : size - i;                         \
        if (inc == 1)                                                     \
            for (R_xlen_t k = 0; k < m; k++)                              \
                buf[k] = (T) (n1 + k + i);                                \
        else                                                              \
            for (R_xlen_t k = 0; k < m; k++)                              \
                buf[k] = (T) (n1 - k - i);                                \
        *ncopy = m;                                                       \
        return 1;                                                         \
    }
OWN_REGION(own_intseq_region, int, R_xlen_t)
OWN_REGION(own_realseq_region, double, double)
#undef OWN_REGION
/* (no own class has these types) */
#define no_own_region(sx, i, n, buf, ncopy) 0

/* R: altrep.c:INTEGER_GET_REGION, REAL_GET_REGION, LOGICAL_GET_REGION,
 * RAW_GET_REGION, COMPLEX_GET_REGION. GNU R's does not guard i < 0 or n <= 0
 * up front; returning 0 before touching sx avoids out-of-bounds reads, negative
 * counts, and spurious materialization. */
#define GET_REGION(NAME, T, OR_NULL, OWN)                                 \
    R_xlen_t(NAME)(SEXP sx, R_xlen_t i, R_xlen_t n, T *buf)               \
    {                                                                     \
        if (i < 0 || n <= 0)                                              \
            return 0;                                                     \
        const T *x = OR_NULL(sx);                                         \
        if (x != NULL) {                                                  \
            R_xlen_t size = XLENGTH(sx);                                  \
            R_xlen_t ncopy = size - i > n ? n : size - i;                 \
            for (R_xlen_t k = 0; k < ncopy; k++)                          \
                buf[k] = x[k + i];                                        \
            return ncopy;                                                 \
        }                                                                 \
        R_xlen_t ncopy;                                                   \
        if (own_seq(sx) && OWN(sx, i, n, buf, &ncopy))                    \
            return ncopy;                                                 \
        return robigo_rtapi_alt_get_region(sx, i, n, buf);                \
    }
GET_REGION(INTEGER_GET_REGION, int, INTEGER_OR_NULL, own_intseq_region)
GET_REGION(REAL_GET_REGION, double, REAL_OR_NULL, own_realseq_region)
GET_REGION(LOGICAL_GET_REGION, int, DATAPTR_OR_NULL, no_own_region)
GET_REGION(RAW_GET_REGION, Rbyte, DATAPTR_OR_NULL, no_own_region)
GET_REGION(COMPLEX_GET_REGION, Rcomplex, DATAPTR_OR_NULL, no_own_region)
#undef GET_REGION
#undef no_own_region

/* R: altrep.c:INTEGER_IS_SORTED, Rinternals.h:1155 SORTED_* enum */
static inline int std_is_sorted(SEXP x)
{
    switch ((RB_EXTRA(x) & 0x0e00u) >> 9) {
    case 1: return 0;  /* KNOWN_UNSORTED */
    case 2: return 1;  /* SORTED_INCR */
    case 3: return 2;  /* SORTED_INCR_NA_1ST */
    case 4: return -1; /* SORTED_DECR */
    case 5: return -2; /* SORTED_DECR_NA_1ST */
    default: return INT_MIN; /* UNKNOWN_SORTEDNESS */
    }
}
#define IS_SORTED(TYPE, SEXP_T)                                                    \
    int(TYPE##_IS_SORTED)(SEXP x)                                                  \
    {                                                                              \
        if (RB_IS_ALTREP(x)) return robigo_rtapi_alt_is_sorted(x);                 \
        return RB_TYPE(x) == (SEXP_T) ? std_is_sorted(x) : INT_MIN;                \
    }
#define NO_NA(TYPE, SEXP_T)                                                        \
    int(TYPE##_NO_NA)(SEXP x)                                                      \
    {                                                                              \
        if (RB_IS_ALTREP(x)) return robigo_rtapi_alt_no_na(x);                     \
        return RB_TYPE(x) == (SEXP_T) && ((RB_EXTRA(x) & 0x1000u) != 0);           \
    }
IS_SORTED(INTEGER, INTSXP) /* (LOGICAL_IS_SORTED is libR's own: attribute_hidden) */
IS_SORTED(REAL, REALSXP)
IS_SORTED(STRING, STRSXP)
NO_NA(INTEGER, INTSXP)
NO_NA(REAL, REALSXP)
NO_NA(LOGICAL, LGLSXP)
NO_NA(STRING, STRSXP)
#undef IS_SORTED
#undef NO_NA

/* R: memory.c:IS_SCALAR */
int (IS_SCALAR)(SEXP x, int type) { return RB_TYPE(x) == type && XLENGTH(x) == 1; }

/* R: util.c:R_strtod, R_atof */
double R_strtod5(const char *str, char **endptr, char dec, Rboolean NA, int exact);
double (R_strtod)(const char *str, char **endptr) { return R_strtod5(str, endptr, '.', 0, 0); }
double (R_atof)(const char *str) { return R_strtod5(str, NULL, '.', 0, 0); }

/* R: memory.c:DATAPTR_RW */
void *(DATAPTR_RW)(SEXP x) { return DATAPTR(x); }

int *(LOGICAL)(SEXP x)
{
    if (RB_TYPE(x) != LGLSXP)
        robigo_rtapi_type_error("LOGICAL", "logical", x);
    return dataptr(x);
}

const int *(LOGICAL_RO)(SEXP x)
{
    if (RB_TYPE(x) != LGLSXP)
        robigo_rtapi_type_error("LOGICAL", "logical", x);
    return dataptr_ro(x);
}

int *(INTEGER)(SEXP x)
{
    if (RB_TYPE(x) != INTSXP && RB_TYPE(x) != LGLSXP)
        robigo_rtapi_type_error("INTEGER", "integer", x);
    return dataptr(x);
}

const int *(INTEGER_RO)(SEXP x)
{
    if (RB_TYPE(x) != INTSXP && RB_TYPE(x) != LGLSXP)
        robigo_rtapi_type_error("INTEGER", "integer", x);
    return dataptr_ro(x);
}

double *(REAL)(SEXP x)
{
    if (RB_TYPE(x) != REALSXP)
        robigo_rtapi_type_error("REAL", "numeric", x);
    return dataptr(x);
}

const double *(REAL_RO)(SEXP x)
{
    if (RB_TYPE(x) != REALSXP)
        robigo_rtapi_type_error("REAL", "numeric", x);
    return dataptr_ro(x);
}

Rcomplex *(COMPLEX)(SEXP x)
{
    if (RB_TYPE(x) != CPLXSXP)
        robigo_rtapi_type_error("COMPLEX", "complex", x);
    return dataptr(x);
}

const Rcomplex *(COMPLEX_RO)(SEXP x)
{
    if (RB_TYPE(x) != CPLXSXP)
        robigo_rtapi_type_error("COMPLEX", "complex", x);
    return dataptr_ro(x);
}

Rbyte *(RAW)(SEXP x)
{
    if (RB_TYPE(x) != RAWSXP)
        robigo_rtapi_type_error("RAW", "raw", x);
    return dataptr(x);
}

const Rbyte *(RAW_RO)(SEXP x)
{
    if (RB_TYPE(x) != RAWSXP)
        robigo_rtapi_type_error("RAW", "raw", x);
    return dataptr_ro(x);
}

const char *(R_CHAR)(SEXP x)
{
    if (RB_TYPE(x) != CHARSXP)
        robigo_rtapi_type_error("CHAR", "CHARSXP", x);
    return (const char *) ((char *) x + ROBIGO_CHAR_OFF_DATA);
}

SEXP (STRING_ELT)(SEXP x, R_xlen_t i)
{
    if (RB_TYPE(x) != STRSXP)
        robigo_rtapi_type_error("STRING_ELT", "character vector", x);
    if (RB_IS_ALTREP(x)) {
        SEXP ex = own_expanded(x);
        if (ex != NULL) {
            if (i < 0 || i >= RB_LEN(ex))
                robigo_rtapi_index_error("STRING_ELT", i, RB_LEN(ex));
            return seen(((SEXP *) RB_DATA(ex))[i]);
        }
        R_xlen_t len = ALTREP_LENGTH(x);
        if (i < 0 || i >= len)
            robigo_rtapi_index_error("STRING_ELT", i, len);
        return seen(ALTSTRING_ELT(x, i));
    }
    if (i < 0 || i >= RB_LEN(x))
        robigo_rtapi_index_error("STRING_ELT", i, RB_LEN(x));
    return seen(((SEXP *) RB_DATA(x))[i]);
}

SEXP (VECTOR_ELT)(SEXP x, R_xlen_t i)
{
    int t = RB_TYPE(x);
    if (t != VECSXP && t != EXPRSXP && t != WEAKREFSXP)
        robigo_rtapi_type_error("VECTOR_ELT", "list", x);
    if (RB_IS_ALTREP(x)) {
        R_xlen_t len = ALTREP_LENGTH(x);
        if (i < 0 || i >= len)
            robigo_rtapi_index_error("VECTOR_ELT", i, len);
        return seen(robigo_rtapi_altlist_elt(x, i));
    }
    if (i < 0 || i >= RB_LEN(x))
        robigo_rtapi_index_error("VECTOR_ELT", i, RB_LEN(x));
    return seen(((SEXP *) RB_DATA(x))[i]);
}

void (SET_STRING_ELT)(SEXP x, R_xlen_t i, SEXP v)
{
    if (RB_TYPE(x) != STRSXP)
        robigo_rtapi_type_error("SET_STRING_ELT", "character vector", x);
    if (RB_TYPE(v) != CHARSXP)
        robigo_rtapi_charsxp_error(v);
    if (RB_IS_ALTREP(x)) {
        R_xlen_t len = ALTREP_LENGTH(x);
        if (i < 0 || i >= len)
            robigo_rtapi_set_index_error("SET_STRING_ELT", i, len);
        robigo_rtapi_altstring_set_elt(x, i, v);
        return;
    }
    if (i < 0 || i >= RB_LEN(x))
        robigo_rtapi_set_index_error("SET_STRING_ELT", i, RB_LEN(x));
    if (RB_EXTRA(x) & 0x1e00u)
        RB_EXTRA(x) &= (uint16_t) ~0x1e00u;
    robigo_rtapi_store(x, (SEXP *) RB_DATA(x) + i, v);
}

SEXP (SET_VECTOR_ELT)(SEXP x, R_xlen_t i, SEXP v)
{
    int t = RB_TYPE(x);
    if (t != VECSXP && t != EXPRSXP && t != WEAKREFSXP)
        robigo_rtapi_type_error("SET_VECTOR_ELT", "list", x);
    if (RB_IS_ALTREP(x)) {
        R_xlen_t len = ALTREP_LENGTH(x);
        if (i < 0 || i >= len)
            robigo_rtapi_set_index_error("SET_VECTOR_ELT", i, len);
        robigo_rtapi_altlist_set_elt(x, i, v);
        return v;
    }
    if (i < 0 || i >= RB_LEN(x))
        robigo_rtapi_set_index_error("SET_VECTOR_ELT", i, RB_LEN(x));
    robigo_rtapi_store(x, (SEXP *) RB_DATA(x) + i, v);
    return v;
}

/* ---- pairlists ------------------------------------------------------ */

/* GNU R's accessors check nothing (CHKCONS is TESTING_WRITE_BARRIER's) */
#define CAR_(e) RB_WORD(e, RB_OFF_CAR)
#define CDR_(e) RB_WORD(e, RB_OFF_CDR)
#define TAG_(e) RB_WORD(e, RB_OFF_TAG)

/* memory.c's R_ClosureFormals, R_ClosureBody, R_ClosureEnv and eval.c's
 * R_ClosureExpr: a closure's FORMALS (car), BODY (cdr) and CLOENV (tag),
 * and the expression of its body. BODY is a BCODESXP for a closure compiled
 * by cmpfun or read from a database (robigo's own code hangs off the
 * closure's 4th word, but GNU R's byte code is BODY there too), so
 * R_ClosureExpr is bytecodeExpr(BODY): the byte code's first constant, the
 * source expression. Writing into the cells they reach is tracked
 * (robigo_rtapi_store). */
SEXP (R_ClosureFormals)(SEXP x) { return seen(CAR_(x)); }
SEXP (R_ClosureBody)(SEXP x) { return seen(CDR_(x)); }
SEXP (R_ClosureEnv)(SEXP x) { return seen(TAG_(x)); }
/* R: eval.c:bytecodeExpr (BCODE_CONSTS is a BCODESXP's cdr) */
static SEXP bytecode_expr(SEXP e)
{
    if (e != NULL && RB_TYPE(e) == BCODESXP) {
        SEXP consts = CDR_(e);
        return XLENGTH(consts) > 0 ? VECTOR_ELT(consts, 0) : R_NilValue;
    }
    return seen(e);
}
/* R: eval.c:R_ClosureExpr */
SEXP (R_ClosureExpr)(SEXP x) { return bytecode_expr(CDR_(x)); }

/* Rinlinedfuns.h's ALTREP accessors: an ALTREP object's data1 is its car,
 * data2 its cdr, its class its tag (robigo-heap's layout too) */
int (ALTREP)(SEXP x) { return RB_IS_ALTREP(x) != 0; }
SEXP (ALTREP_CLASS)(SEXP x) { return seen(TAG_(x)); }
SEXP (R_altrep_data1)(SEXP x) { return seen(CAR_(x)); }
SEXP (R_altrep_data2)(SEXP x) { return seen(CDR_(x)); }
void (R_set_altrep_data1)(SEXP x, SEXP v) { robigo_rtapi_store(x, &CAR_(x), v); }
void (R_set_altrep_data2)(SEXP x, SEXP v) { robigo_rtapi_store(x, &CDR_(x), v); }

static inline SEXP robigo_rtapi_printname(SEXP x) { return RTAPI_HOOK(printname)(x); }
/* GNU R's CAR read: a symbol's CAR is its PRINTNAME (one field there),
 * which is the isolate's (H5): the symbol's own CAR is the arena's copy of
 * the name, which C must never see. Every accessor's last CAR is this. */
static inline SEXP robigo_rtapi_env_frame(SEXP env) { return RTAPI_HOOK(env_frame)(env); }
static inline void robigo_rtapi_env_set_enclos(SEXP env, SEXP enclos) { RTAPI_HOOK(env_set_enclos)(env, enclos); }
/* a symbol's CAR is its PRINTNAME, an environment's its FRAME, made from
 * robigo's slot frame (Cx::frame_snapshot): a fresh pairlist per read, so
 * no two reads give the same pointer and writes through it do not reach
 * the environment; R_NilValue for a hashed environment, as GNU R's */
static inline SEXP car_of(SEXP e)
{
    int t = RB_TYPE(e);
    if (t == SYMSXP)
        return robigo_rtapi_printname(e);
    if (t == ENVSXP)
        return robigo_rtapi_env_frame(e);
    return CAR_(e);
}
SEXP (CAR)(SEXP e) { return seen(car_of(e)); }
SEXP (CDR)(SEXP e) { return seen(CDR_(e)); }
SEXP (TAG)(SEXP e) { return seen(TAG_(e)); }
SEXP (CAAR)(SEXP e) { return seen(car_of(CAR_(e))); }
SEXP (CDAR)(SEXP e) { return seen(CDR_(CAR_(e))); }
SEXP (CADR)(SEXP e) { return seen(car_of(CDR_(e))); }
SEXP (CDDR)(SEXP e) { return seen(CDR_(CDR_(e))); }
SEXP (CDDDR)(SEXP e) { return seen(CDR_(CDR_(CDR_(e)))); }
SEXP (CADDR)(SEXP e) { return seen(car_of(CDR_(CDR_(e)))); }
SEXP (CADDDR)(SEXP e) { return seen(car_of(CDR_(CDR_(CDR_(e))))); }
SEXP (CAD4R)(SEXP e) { return seen(car_of(CDR_(CDR_(CDR_(CDR_(e)))))); }
SEXP (CAD5R)(SEXP e) { return seen(car_of(CDR_(CDR_(CDR_(CDR_(CDR_(e))))))); }

/* R: altrep.c:R_altrep_class_name, R_altrep_class_package */
SEXP (R_altrep_class_name)(SEXP x) { return ALTREP(x) ? CAR(ATTRIB(ALTREP_CLASS(x))) : R_NilValue; }
SEXP (R_altrep_class_package)(SEXP x) { return ALTREP(x) ? CADR(ATTRIB(ALTREP_CLASS(x))) : R_NilValue; }

/* GNU R's CHKCONS(x) == NULL || x == R_NilValue: "bad value" */
static inline void check_cons(SEXP x)
{
    if (x == NULL || x == R_NilValue)
        robigo_rtapi_error("bad value");
}

/* robigo's nodes whose car is not an object: an external pointer's
 * address, a primitive's offset (the barrier would read them as one) */
static inline void check_car_object(SEXP x)
{
    int t = RB_TYPE(x);
    if (t == EXTPTRSXP || t == SPECIALSXP || t == BUILTINSXP || t == ENVSXP)
        robigo_rtapi_not_yet("SETCAR of this type");
}

SEXP (SETCAR)(SEXP x, SEXP y)
{
    check_cons(x);
    check_car_object(x);
    if (y == CAR_(x))
        return y;
    robigo_rtapi_store(x, &CAR_(x), y);
    return y;
}

SEXP (SETCDR)(SEXP x, SEXP y)
{
    check_cons(x);
    if (RB_TYPE(x) == ENVSXP) {
        robigo_rtapi_env_set_enclos(x, y);
        return y;
    }
    robigo_rtapi_store(x, &CDR_(x), y);
    return y;
}

void (SET_TAG)(SEXP x, SEXP v)
{
    check_cons(x);
    if (RB_TYPE(x) == ENVSXP)
        robigo_rtapi_not_yet("SET_TAG of an environment");
    robigo_rtapi_store(x, &TAG_(x), v);
}

SEXP (SETCADR)(SEXP x, SEXP y)
{
    if (x == NULL || x == R_NilValue || CDR_(x) == NULL || CDR_(x) == R_NilValue)
        robigo_rtapi_error("bad value");
    SEXP cell = CDR_(x);
    check_car_object(cell);
    robigo_rtapi_store(cell, &CAR_(cell), y);
    return y;
}

SEXP (SETCADDR)(SEXP x, SEXP y)
{
    if (x == NULL || x == R_NilValue || CDR_(x) == NULL || CDR_(x) == R_NilValue ||
        CDDR(x) == NULL || CDDR(x) == R_NilValue)
        robigo_rtapi_error("bad value");
    SEXP cell = CDR_(CDR_(x));
    check_car_object(cell);
    robigo_rtapi_store(cell, &CAR_(cell), y);
    return y;
}

SEXP (SETCADDDR)(SEXP x, SEXP y)
{
    if (x == NULL || x == R_NilValue || CDR_(x) == NULL || CDR_(x) == R_NilValue ||
        CDDR(x) == NULL || CDDR(x) == R_NilValue || CDDDR(x) == NULL || CDDDR(x) == R_NilValue)
        robigo_rtapi_error("bad value");
    SEXP cell = CDR_(CDR_(CDR_(x)));
    check_car_object(cell);
    robigo_rtapi_store(cell, &CAR_(cell), y);
    return y;
}

/* R: dstruct.c:mkFalse — allocates a fresh length-1 LGLSXP set to FALSE. */
extern SEXP Rf_allocVector(SEXPTYPE type, R_xlen_t length);
SEXP Rf_mkFalse(void)
{
    SEXP s = Rf_allocVector(LGLSXP, 1);
    LOGICAL(s)[0] = 0;
    return s;
}

SEXP (SETCAD4R)(SEXP x, SEXP y)
{
    if (x == NULL || x == R_NilValue || CDR_(x) == NULL || CDR_(x) == R_NilValue ||
        CDDR(x) == NULL || CDDR(x) == R_NilValue || CDDDR(x) == NULL || CDDDR(x) == R_NilValue)
        robigo_rtapi_error("bad value");
    SEXP c3 = CDR_(CDR_(CDR_(x)));
    if (CDR_(c3) == NULL || CDR_(c3) == R_NilValue)
        robigo_rtapi_error("bad value");
    SEXP cell = CDR_(c3);
    check_car_object(cell);
    robigo_rtapi_store(cell, &CAR_(cell), y);
    return y;
}

/* ---- symbols -------------------------------------------------------- */

SEXP (PRINTNAME)(SEXP x)
{
    return seen(car_of(x));
}

/* ---- external pointers and weak references ---------------------------- */

void *R_ExternalPtrAddr(SEXP s)
{
    if (RB_TYPE(s) != EXTPTRSXP)
        robigo_rtapi_extptr_error("R_ExternalPtrAddr", s);
    return (void *) CAR_(s);
}

SEXP R_ExternalPtrTag(SEXP s)
{
    if (RB_TYPE(s) != EXTPTRSXP)
        robigo_rtapi_extptr_error("R_ExternalPtrTag", s);
    return seen(TAG_(s));
}

SEXP R_ExternalPtrProtected(SEXP s)
{
    if (RB_TYPE(s) != EXTPTRSXP)
        robigo_rtapi_extptr_error("R_ExternalPtrProtected", s);
    return seen(CDR_(s));
}

void R_ClearExternalPtr(SEXP s)
{
    if (RB_TYPE(s) != EXTPTRSXP)
        robigo_rtapi_extptr_error("R_ClearExternalPtr", s);
    CAR_(s) = NULL;
    RB_EXTRA(s) &= (unsigned short) ~ROBIGO_EXTRA_EXTPTR_EPOCH_TAG; /* an address again */
}

void R_SetExternalPtrAddr(SEXP s, void *p)
{
    if (RB_TYPE(s) != EXTPTRSXP)
        robigo_rtapi_extptr_error("R_SetExternalPtrAddr", s);
    CAR_(s) = (SEXP) p;
    RB_EXTRA(s) &= (unsigned short) ~ROBIGO_EXTRA_EXTPTR_EPOCH_TAG; /* an address again */
}

void R_SetExternalPtrTag(SEXP s, SEXP tag)
{
    if (RB_TYPE(s) != EXTPTRSXP)
        robigo_rtapi_extptr_error("R_SetExternalPtrTag", s);
    robigo_rtapi_store(s, &TAG_(s), tag);
}

void R_SetExternalPtrProtected(SEXP s, SEXP p)
{
    if (RB_TYPE(s) != EXTPTRSXP)
        robigo_rtapi_extptr_error("R_SetExternalPtrProtected", s);
    robigo_rtapi_store(s, &CDR_(s), p);
}

DL_FUNC R_ExternalPtrAddrFn(SEXP s)
{
    if (RB_TYPE(s) != EXTPTRSXP)
        robigo_rtapi_extptr_error("R_ExternalPtrAddrFn", s);
    union { void *p; DL_FUNC fn; } tmp;
    tmp.p = (void *) CAR_(s);
    return tmp.fn;
}

/* (WEAKREF_KEY, WEAKREF_VALUE: elements 0 and 1) */
SEXP R_WeakRefKey(SEXP w)
{
    if (RB_TYPE(w) != WEAKREFSXP)
        robigo_rtapi_error("not a weak reference");
    return seen(((SEXP *) RB_DATA(w))[0]);
}

SEXP R_WeakRefValue(SEXP w)
{
    if (RB_TYPE(w) != WEAKREFSXP)
        robigo_rtapi_error("not a weak reference");
    SEXP v = ((SEXP *) RB_DATA(w))[1];
    /* ENSURE_NAMEDMAX(v): GNU R's REFCNT protocol has no NAMED to set */
    return seen(v);
}

/* ---- the protect stack ---------------------------------------------- */

/* R: memory.c:reset_pp_stack */
static void reset_pp_stack(void *data)
{
    int *poldpps = data;
    robigo_cg->R_PPStackSize = *poldpps;
}

/* R: memory.c:R_signal_protect_error: the overflow's condition signalled
 * from a CTXT_CCODE context whose cend restores R_PPStackSize, which the
 * signal may raise to open the red zone (robigo_rtapi_protect_error): the
 * cend runs as the exit leaves this context, before any cend above it. */
__attribute__((noreturn)) void R_signal_protect_error(void)
{
    if (robigo_cg == NULL || robigo_cg->isolate == NULL)
        robigo_rtapi_no_isolate();
    RCNTXT cntxt;
    int oldpps = robigo_cg->R_PPStackSize;

    Rf_begincontext(&cntxt, CTXT_CCODE, R_NilValue, R_BaseEnv, R_BaseEnv, R_NilValue, R_NilValue);
    cntxt.cend = &reset_pp_stack;
    cntxt.cenddata = &oldpps;
    robigo_rtapi_protect_error();
}

__attribute__((noreturn)) void R_signal_reprotect_error(PROTECT_INDEX i)
{
    robigo_rtapi_reprotect_error(i);
}

SEXP Rf_protect(SEXP s)
{
    struct robigo_cglobals *g = robigo_cg;
    if (g->R_PPStackTop >= g->R_PPStackSize)
        R_signal_protect_error();
    int idx = g->R_PPStackTop++;
    if (idx >= 0)
        g->R_PPStack[idx] = s;
    return s;
}

void Rf_unprotect(int l)
{
    struct robigo_cglobals *g = robigo_cg;
    if (__builtin_expect(g->isolate == NULL, 0))
        robigo_rtapi_no_isolate();
    if (__builtin_expect(g->R_PPStackTop >= l, 1))
        g->R_PPStackTop -= l;
    else
        robigo_rtapi_unprotect_underflow(l);
}

void R_ProtectWithIndex(SEXP s, PROTECT_INDEX *pi)
{
    Rf_protect(s);
    *pi = robigo_cg->R_PPStackTop - 1;
}

void R_Reprotect(SEXP s, PROTECT_INDEX i)
{
    struct robigo_cglobals *g = robigo_cg;
    if (i >= g->R_PPStackTop || i < 0)
        robigo_rtapi_reprotect_error(i);
    g->R_PPStack[i] = s;
}

void Rf_unprotect_ptr(SEXP s)
{
    struct robigo_cglobals *g = robigo_cg;
    int i = g->R_PPStackTop;
    do {
        if (i <= 0)
            robigo_rtapi_error("unprotect_ptr: pointer not found");
    } while (g->R_PPStack[--i] != s);
    while (++i < g->R_PPStackTop)
        g->R_PPStack[i - 1] = g->R_PPStack[i];
    g->R_PPStackTop--;
}

/* ---- messages --------------------------------------------------------- */

/* GNU R's BUFSIZE (errors.c) */
#define BUFSIZE 8192

/* Rvsnprintf_mbcs (errors.c): vsnprintf into a buffer of size, which, if
 * the text did not fit, ends at the last complete character (a UTF-8
 * locale: robigo's). */
static void vsnprintf_mbcs(char *buf, size_t size, const char *format, va_list ap)
{
    int val = vsnprintf(buf, size, format, ap);
    if (size) {
        if (val < 0 || (size_t) val >= size) {
            /* mbcsTruncateToValid: drop a trailing incomplete UTF-8 sequence */
            size_t n = strlen(buf);
            size_t i = n;
            while (i > 0 && (((unsigned char) buf[i - 1]) & 0xC0) == 0x80)
                i--;
            if (i > 0 && ((unsigned char) buf[i - 1]) >= 0xC0) {
                unsigned char c = (unsigned char) buf[i - 1];
                size_t need = c >= 0xF0 ? 4 : c >= 0xE0 ? 3 : 2;
                if (n - (i - 1) < need)
                    buf[i - 1] = '\0';
            }
        }
    }
}

static size_t min_size(size_t a, size_t b)
{
    return a < b ? a : b;
}

void Rf_error(const char *format, ...)
{
    char buf[BUFSIZE];
    va_list ap;
    va_start(ap, format);
    /* R: errors.c:error (min(BUFSIZE, R_WarnLength)) */
    vsnprintf_mbcs(buf, min_size(BUFSIZE, (size_t) robigo_rtapi_warn_length()), format, ap);
    va_end(ap);
    robigo_rtapi_error(buf);
}

/* R: memory.c:R_BadLongVector */
int R_BadLongVector(SEXP x, const char *file, int line)
{
    (void) x;
    char buf[BUFSIZE];
    snprintf(buf, sizeof buf, "long vectors not supported yet: %s:%d", file, line);
    robigo_rtapi_error(buf);
}

void Rf_errorcall(SEXP call, const char *format, ...)
{
    char buf[BUFSIZE];
    va_list ap;
    va_start(ap, format);
    /* R: errors.c:errorcall -> verrorcall_dflt formats into errbuf */
    vsnprintf_mbcs(buf, BUFSIZE, format, ap);
    va_end(ap);
    robigo_rtapi_errorcall(call, buf);
}

void Rf_warning(const char *format, ...)
{
    char buf[BUFSIZE];
    va_list ap;
    va_start(ap, format);
    /* R: errors.c:warning (psize = min(BUFSIZE, R_WarnLength + 1)) */
    vsnprintf_mbcs(buf, min_size(BUFSIZE, (size_t) robigo_rtapi_warn_length() + 1), format, ap);
    va_end(ap);
    /* (its trailing newline is removed by Cx::warning) */
    robigo_rtapi_warning(buf);
}

void Rf_warningcall(SEXP call, const char *format, ...)
{
    char buf[BUFSIZE];
    va_list ap;
    va_start(ap, format);
    vsnprintf_mbcs(buf, BUFSIZE, format, ap);
    va_end(ap);
    robigo_rtapi_warningcall(call, buf);
}

void Rf_warningcall_immediate(SEXP call, const char *format, ...)
{
    char buf[BUFSIZE];
    va_list ap;
    va_start(ap, format);
    vsnprintf_mbcs(buf, BUFSIZE, format, ap);
    va_end(ap);
    robigo_rtapi_warningcall_immediate(call, buf);
}

/* R: printutils.c:Rvprintf and REvprintf, as Rscript has them: every byte
 * vsnprintf makes reaches the console (GNU R's vfprintf to R_Outputfile or
 * R_Consolefile). Text longer than the buffer is formatted again into a
 * heap block, and if that cannot be had the truncated text is written, as
 * REvprintf does without a console file. */
static void vprint(int to_stderr, const char *format, va_list ap)
{
    char buf[BUFSIZE];
    va_list aq;
    va_copy(aq, ap);
    int n = vsnprintf(buf, sizeof buf, format, aq);
    va_end(aq);
    if (n < 0)
        return;
    if ((size_t) n < sizeof buf) {
        robigo_rtapi_print(to_stderr, buf, (size_t) n);
        return;
    }
    /* (the console write is a leaf: it neither collects nor jumps, so the
     * block is always freed) */
    char *big = malloc((size_t) n + 1);
    if (big != NULL && vsnprintf(big, (size_t) n + 1, format, ap) == n)
        robigo_rtapi_print(to_stderr, big, (size_t) n);
    else
        robigo_rtapi_print(to_stderr, buf, strlen(buf));
    free(big);
}

void Rprintf(const char *format, ...)
{
    va_list ap;
    va_start(ap, format);
    vprint(0, format, ap);
    va_end(ap);
}

void REprintf(const char *format, ...)
{
    va_list ap;
    va_start(ap, format);
    vprint(1, format, ap);
    va_end(ap);
}

void Rvprintf(const char *format, va_list arg)
{
    vprint(0, format, arg);
}

void REvprintf(const char *format, va_list arg)
{
    vprint(1, format, arg);
}

/* ---- C-level tryCatch (errors.c) --------------------------------------- */

/* barrier.c: package code called from a frame without unwind tables, where
 * a C++ exception it throws stops (this file has tables; build.rs) */
#ifdef _WIN32
#define RB_HIDDEN
#else
#define RB_HIDDEN __attribute__((visibility("hidden")))
#endif
RB_HIDDEN SEXP robigo_rtapi_barrier_body(SEXP (*f)(void *), void *data);
RB_HIDDEN void robigo_rtapi_barrier_cleanup(void (*f)(void *, Rboolean), void *data, Rboolean jump);
RB_HIDDEN SEXP robigo_rtapi_barrier_map(SEXP (*f)(SEXP, SEXP, void *), SEXP tag, SEXP attr, void *data);

/* errors.c's tryCatchData_t; trycatch.rs reads it (TryCatchData) */
typedef struct {
    SEXP (*body)(void *);
    void *bdata;
    SEXP (*handler)(SEXP, void *);
    void *hdata;
    void (*finally)(void *);
    void *fdata;
    int suspended;
} robigo_trycatch_t;

static inline SEXP robigo_rtapi_try_catch(robigo_trycatch_t *tcd, SEXP conds, int fin) { return RTAPI_HOOK(try_catch)(tcd, conds, fin); }
static inline SEXP robigo_rtapi_push_error_handler(robigo_trycatch_t *tcd) { return RTAPI_HOOK(push_error_handler)(tcd); }
static inline void robigo_rtapi_set_handler_stack(SEXP old) { RTAPI_HOOK(set_handler_stack)(old); }

static SEXP default_tryCatch_handler(SEXP cond, void *data)
{
    (void)cond;
    (void)data;
    return R_NilValue;
}

static void default_tryCatch_finally(void *data)
{
    (void)data;
}

/* R: errors.c:R_tryCatchError */
SEXP R_tryCatchError(SEXP (*body)(void *), void *bdata, SEXP (*handler)(SEXP, void *), void *hdata)
{
    SEXP val;
    SEXP cond = Rf_mkString("error");

    Rf_protect(cond);
    val = R_tryCatch(body, bdata, cond, handler, hdata, NULL, NULL);
    Rf_unprotect(1);
    return val;
}

/* R: errors.c:R_tryCatch. The R part (the interrupts' state, the call of
 * trycatch_callback) is the entry's (trycatch.rs). */
SEXP R_tryCatch(SEXP (*body)(void *), void *bdata, SEXP conds, SEXP (*handler)(SEXP, void *), void *hdata,
                void (*finally)(void *), void *fdata)
{
    if (body == NULL)
        Rf_error("must supply a body function");
    robigo_trycatch_t tcd = {
        .body = body,
        .bdata = bdata,
        .handler = handler != NULL ? handler : default_tryCatch_handler,
        .hdata = hdata,
        .finally = finally != NULL ? finally : default_tryCatch_finally,
        .fdata = fdata,
        .suspended = 0,
    };
    if (conds == NULL)
        conds = Rf_allocVector(STRSXP, 0);
    Rf_protect(conds);
    SEXP val = robigo_rtapi_try_catch(&tcd, conds, finally != NULL);
    Rf_unprotect(1);
    return val;
}

/* R: errors.c:R_withCallingErrorHandler. The handler's closure and entry
 * are the entry's (trycatch.rs); the body is called here, from C, as GNU R
 * calls it. */
SEXP R_withCallingErrorHandler(SEXP (*body)(void *), void *bdata, SEXP (*handler)(SEXP, void *), void *hdata)
{
    if (body == NULL)
        Rf_error("must supply a body function");
    robigo_trycatch_t tcd = {
        .handler = handler != NULL ? handler : default_tryCatch_handler,
        .hdata = hdata,
    };
    SEXP oldstack = robigo_rtapi_push_error_handler(&tcd);
    Rf_protect(oldstack);
    SEXP val = robigo_rtapi_barrier_body(body, bdata);
    robigo_rtapi_set_handler_stack(oldstack);
    Rf_unprotect(1);
    return val;
}

/* ---- R_UnwindProtect -------------------------------------------------- */

/* R: context.c:R_UnwindProtect. The context and fun's call are the
 * export's (robigo_rtapi_unwind_protect, which leaves the continuation
 * owning the exit's record if one stopped there); the cleanup runs here. */
SEXP R_UnwindProtect(SEXP (*fun)(void *data), void *data, void (*cleanfun)(void *data, Rboolean jump),
                     void *cleandata, SEXP cont)
{
    SEXP result;
    if (cont == NULL) {
        Rf_protect(cont = R_MakeUnwindCont());
        result = R_UnwindProtect(fun, data, cleanfun, cleandata, cont);
        Rf_unprotect(1);
        return result;
    }
    if (cont == R_NilValue) {
        /* not a token (NULL asks for one): GNU R calls fun, then its
         * SETCAR(cont, result) fails on R_NilValue, inside the unwind
         * context, whose call is R_NilValue (memory.c:SETCAR) */
        robigo_rtapi_barrier_body(fun, data);
        robigo_rtapi_errorcall(R_NilValue, "bad value");
    }
    Rboolean jump = robigo_rtapi_unwind_protect(fun, data, cont, &result);
    robigo_rtapi_barrier_cleanup(cleanfun, cleandata, jump);
    if (jump)
        R_ContinueUnwind(cont);
    return seen(result);
}

/* ---- what GNU R's base-package natives use (the A5 note) ------------- */

/* R: memory.c:R_chk_calloc, R_chk_realloc, R_chk_free (glibc's calloc
 * works for 0 elements: HAVE_WORKING_CALLOC) */
void *R_chk_calloc(size_t nelem, size_t elsize)
{
    void *p = calloc(nelem, elsize);
    if (!p) {
        char msg[128];
        snprintf(msg, sizeof msg, "'R_Calloc' could not allocate memory (%llu of %llu bytes)",
                 (unsigned long long) nelem, (unsigned long long) elsize);
        robigo_rtapi_error(msg);
    }
    return p;
}

void *R_chk_realloc(void *ptr, size_t size)
{
    void *p;
    /* Protect against broken realloc */
    if (ptr) p = realloc(ptr, size); else p = malloc(size);
    if (!p) {
        char msg[128];
        snprintf(msg, sizeof msg, "'R_Realloc' could not re-allocate memory (%llu bytes)", (unsigned long long) size);
        robigo_rtapi_error(msg);
    }
    return p;
}

void R_chk_free(void *ptr)
{
    if (ptr) free(ptr);
}

/* R: memory.c:R_chk_memcpy, R_chk_memset */
void *R_chk_memcpy(void *dest, const void *src, size_t n)
{
    if (n >= PTRDIFF_MAX)
        Rf_error("object is too large (%llu bytes)", (unsigned long long) n);
    return n ? memcpy(dest, src, n) : dest;
}

void *R_chk_memset(void *s, int c, size_t n)
{
    if (n >= PTRDIFF_MAX)
        Rf_error("object is too large (%llu bytes)", (unsigned long long) n);
    return n ? memset(s, c, n) : s;
}

/* R: Rinlinedfuns.h's predicates, as libR exports them */
Rboolean (Rf_isNull)(SEXP s) { return RB_TYPE(s) == NILSXP; }
Rboolean (Rf_isSymbol)(SEXP s) { return RB_TYPE(s) == SYMSXP; }
Rboolean (Rf_isLogical)(SEXP s) { return RB_TYPE(s) == LGLSXP; }
Rboolean (Rf_isReal)(SEXP s) { return RB_TYPE(s) == REALSXP; }
Rboolean (Rf_isComplex)(SEXP s) { return RB_TYPE(s) == CPLXSXP; }
Rboolean (Rf_isExpression)(SEXP s) { return RB_TYPE(s) == EXPRSXP; }
Rboolean (Rf_isEnvironment)(SEXP s) { return RB_TYPE(s) == ENVSXP; }
Rboolean (Rf_isString)(SEXP s) { return RB_TYPE(s) == STRSXP; }
Rboolean (Rf_isObject)(SEXP s) { return OBJECT(s) != 0; }
Rboolean (Rf_isS4)(SEXP s) { return IS_S4_OBJECT(s); }
Rboolean (Rf_isFunction)(SEXP s)
{
    int t = RB_TYPE(s);
    return t == CLOSXP || t == BUILTINSXP || t == SPECIALSXP;
}
Rboolean (Rf_isPrimitive)(SEXP s)
{
    int t = RB_TYPE(s);
    return t == BUILTINSXP || t == SPECIALSXP;
}
Rboolean (Rf_isList)(SEXP s) { return s == R_NilValue || RB_TYPE(s) == LISTSXP; }
Rboolean (Rf_isNewList)(SEXP s) { return s == R_NilValue || RB_TYPE(s) == VECSXP; }
Rboolean (Rf_isPairList)(SEXP s)
{
    switch (RB_TYPE(s)) {
    case NILSXP: case LISTSXP: case LANGSXP: case DOTSXP: return 1;
    default: return 0;
    }
}
Rboolean (Rf_isLanguage)(SEXP s) { return s == R_NilValue || RB_TYPE(s) == LANGSXP; }
Rboolean (Rf_isVectorAtomic)(SEXP s)
{
    switch (RB_TYPE(s)) {
    case LGLSXP: case INTSXP: case REALSXP: case CPLXSXP: case STRSXP: case RAWSXP: return 1;
    default: return 0;
    }
}
Rboolean (Rf_isVectorList)(SEXP s)
{
    int t = RB_TYPE(s);
    return t == VECSXP || t == EXPRSXP;
}
Rboolean (Rf_isVector)(SEXP s) { return Rf_isVectorAtomic(s) || Rf_isVectorList(s); }
/* R: Rinlinedfuns.h:isVectorizable */
Rboolean (Rf_isVectorizable)(SEXP s)
{
    if (s == R_NilValue)
        return 1;
    if (Rf_isNewList(s)) {
        R_xlen_t n = XLENGTH(s);
        for (R_xlen_t i = 0; i < n; i++) {
            SEXP e = VECTOR_ELT(s, i);
            if (!Rf_isVector(e) || XLENGTH(e) > 1)
                return 0;
        }
        return 1;
    }
    if (Rf_isList(s)) {
        for (; s != R_NilValue; s = CDR(s)) {
            SEXP e = CAR(s);
            if (!Rf_isVector(e) || LENGTH(e) > 1)
                return 0;
        }
        return 1;
    }
    return 0;
}
Rboolean (Rf_isValidString)(SEXP x)
{
    return RB_TYPE(x) == STRSXP && LENGTH(x) > 0 && RB_TYPE(STRING_ELT(x, 0)) != NILSXP;
}
Rboolean (Rf_isValidStringF)(SEXP x)
{
    return Rf_isValidString(x) && R_CHAR(STRING_ELT(x, 0))[0] != '\0';
}
Rboolean (Rf_isScalarString)(SEXP x)
{
    return RB_TYPE(x) == STRSXP && XLENGTH(x) == 1;
}

/* R: arithmetic.c:R_IsNA, R_IsNaN, R_finite, R_isnancpp, imax2, imin2, fmin2, fmax2 */
static inline int r_is_na_bits(double x)
{
    uint64_t bits;
    memcpy(&bits, &x, sizeof bits);
    return (uint32_t) (bits & 0xffffffffu) == 1954u;
}
int R_IsNA(double x) { return __builtin_isnan(x) && r_is_na_bits(x); }
int R_IsNaN(double x) { return __builtin_isnan(x) && !r_is_na_bits(x); }
int R_finite(double x) { return __builtin_isfinite(x); }
int R_isnancpp(double x) { return __builtin_isnan(x) != 0; }
int Rf_imax2(int x, int y) { return (x < y) ? y : x; }
int Rf_imin2(int x, int y) { return (x < y) ? x : y; }
double Rf_fmin2(double x, double y)
{
    if (__builtin_isnan(x) || __builtin_isnan(y))
        return x + y;
    return (x < y) ? x : y;
}
double Rf_fmax2(double x, double y)
{
    if (__builtin_isnan(x) || __builtin_isnan(y))
        return x + y;
    return (x < y) ? y : x;
}

/* R: util.c:Rf_strchr, Rf_strchr_const. GNU R walks multibyte characters
 * only in a multibyte locale other than UTF-8; robigo models UTF-8 and C,
 * where it is strchr. */
char *Rf_strchr(char *s, int c) { return strchr(s, c); }
const char *Rf_strchr_const(const char *s, int c) { return strchr(s, c); }

/* R: platform.c's dirent wrappers (Unix) */
#include <dirent.h>
#include <errno.h>
struct R_dirent { char *d_name; };
struct R_DIR_INTERNAL { DIR *dirp; struct R_dirent de; };
typedef struct R_DIR_INTERNAL R_DIR;
R_DIR *R_opendir(const char *name);
struct R_dirent *R_readdir(R_DIR *rdir);
int R_closedir(R_DIR *rdir);

static inline void robigo_rtapi_note_dir_listed(const char *name) { RTAPI_HOOK(note_dir_listed)(name); }

R_DIR *R_opendir(const char *name)
{
    R_DIR *rdir = malloc(sizeof(R_DIR));
    if (!rdir) {
        errno = ENOMEM;
        return NULL;
    }
    robigo_rtapi_note_dir_listed(name);
    rdir->dirp = opendir(name); /* inputs: recorded by robigo_rtapi_note_dir_listed above */
    if (!rdir->dirp) {
        free(rdir);
        return NULL;
    }
    return rdir;
}

struct R_dirent *R_readdir(R_DIR *rdir)
{
    if (!rdir) {
        errno = EFAULT;
        return NULL;
    }
    struct dirent *de = readdir(rdir->dirp);
    if (de) {
        rdir->de.d_name = de->d_name;
        return &rdir->de;
    } else
        return NULL;
}

int R_closedir(R_DIR *rdir)
{
    if (!rdir) {
        errno = EFAULT;
        return -1;
    }
    int res = closedir(rdir->dirp);
    free(rdir);
    return res;
}

/* R: memory.c's precious multi-sets, composed of the API as GNU R composes
 * them (the allocations are entries; PROTECT is the protect stack's) */
SEXP R_NewPreciousMSet(int initialSize)
{
    SEXP npreserved, mset, isize;

    /* npreserved is modified in place */
    npreserved = Rf_allocVector(INTSXP, 1);
    INTEGER(npreserved)[0] = 0;
    Rf_protect(mset = Rf_cons(R_NilValue, npreserved));
    /* isize is not modified in place */
    if (initialSize < 0)
        robigo_rtapi_error("'initialSize' must be non-negative");
    isize = Rf_ScalarInteger(initialSize);
    SET_TAG(mset, isize);
    Rf_unprotect(1); /* mset */
    return mset;
}

static void checkMSet(SEXP mset)
{
    SEXP store = CAR(mset);
    SEXP npreserved = CDR(mset);
    SEXP isize = TAG(mset);
    if (((store != R_NilValue) && (RB_TYPE(store) != VECSXP)) ||
        (RB_TYPE(npreserved) != INTSXP || XLENGTH(npreserved) != 1) ||
        (RB_TYPE(isize) != INTSXP || XLENGTH(isize) != 1))
        robigo_rtapi_error("Invalid mset");
}

void R_PreserveInMSet(SEXP x, SEXP mset)
{
    if (x == R_NilValue || RB_TYPE(x) == SYMSXP)
        return; /* no need to preserve */
    Rf_protect(x);
    checkMSet(mset);
    SEXP store = CAR(mset);
    int *n = INTEGER(CDR(mset));
    if (store == R_NilValue) {
        R_xlen_t newsize = INTEGER(TAG(mset))[0];
        if (newsize == 0)
            newsize = 4; /* default minimum size */
        store = Rf_allocVector(VECSXP, newsize);
        SETCAR(mset, store);
    }
    R_xlen_t size = XLENGTH(store);
    if (*n == size) {
        R_xlen_t newsize = 2 * size;
        if (newsize >= INT_MAX || newsize < size)
            robigo_rtapi_error("Multi-set overflow");
        SEXP newstore = Rf_protect(Rf_allocVector(VECSXP, newsize));
        for (R_xlen_t i = 0; i < size; i++)
            SET_VECTOR_ELT(newstore, i, VECTOR_ELT(store, i));
        SETCAR(mset, newstore);
        Rf_unprotect(1); /* newstore */
        store = newstore;
    }
    Rf_unprotect(1); /* x */
    SET_VECTOR_ELT(store, (*n)++, x);
}

/* R: Rinlinedfuns.h:elt (the i-th element of a pairlist; R_NilValue out
 * of range) */
SEXP Rf_elt(SEXP list, int i)
{
    SEXP result = list;
    if ((i < 0) || (i > Rf_length(list)))
        return R_NilValue;
    for (int j = 0; j < i; j++)
        result = CDR(result);
    return CAR(result);
}

/* R: Rinlinedfuns.h:lastElt (the last cell of a pairlist) */
SEXP Rf_lastElt(SEXP list)
{
    SEXP result = R_NilValue;
    while (list != R_NilValue) {
        result = list;
        list = CDR(list);
    }
    return result;
}

/* R: Rinlinedfuns.h:list6, lang6, ScalarComplex; memory.c:allocVector3, S_alloc, S_realloc */
SEXP Rf_list6(SEXP s, SEXP t, SEXP u, SEXP v, SEXP w, SEXP x)
{
    Rf_protect(s);
    SEXP tail = Rf_list5(t, u, v, w, x);
    Rf_protect(tail);
    SEXP ans = Rf_cons(s, tail);
    Rf_unprotect(2);
    return ans;
}

SEXP Rf_lang6(SEXP s, SEXP t, SEXP u, SEXP v, SEXP w, SEXP x)
{
    Rf_protect(s);
    SEXP tail = Rf_list5(t, u, v, w, x);
    Rf_protect(tail);
    SEXP ans = Rf_lcons(s, tail);
    Rf_unprotect(2);
    return ans;
}

SEXP Rf_ScalarComplex(Rcomplex x)
{
    return robigo_rtapi_scalar_complex(x.r, x.i);
}

SEXP Rf_allocVector3(SEXPTYPE type, R_xlen_t length, R_allocator_t *allocator)
{
    if (allocator != NULL)
        robigo_rtapi_not_yet("allocVector3 with a custom R_allocator_t");
    return Rf_allocVector(type, length);
}

char *S_alloc(long nelem, int eltsize)
{
    size_t size = (size_t) nelem * (size_t) eltsize;
    char *p = R_alloc((size_t) nelem, eltsize);
    if (p)
        memset(p, 0, size);
    return p;
}

char *S_realloc(char *p, long new_n, long old_n, int size)
{
    if (new_n <= old_n)
        return p;
    char *q = R_alloc((size_t) new_n, size);
    size_t nold = (size_t) old_n * (size_t) size;
    if (nold)
        memcpy(q, p, nold);
    memset(q + nold, 0, (size_t) new_n * (size_t) size - nold);
    return q;
}

/* ---- R 4.6 attribute API (attrib.c) ------------------------------------ */

/* R: attrib.c:isListWithNames */
static bool is_list_with_names(SEXP x)
{
    switch (RB_TYPE(x)) {
    case LISTSXP:
    case LANGSXP:
    case DOTSXP:
        while (x != R_NilValue) {
            if (TAG(x) != R_NilValue)
                return true;
            x = CDR(x);
        }
        return false;
    default:
        return false;
    }
}

/* R: attrib.c:R_mapAttrib */
SEXP R_mapAttrib(SEXP x, SEXP (*FUN)(SEXP, SEXP, void *), void *data)
{
    PROTECT_INDEX api;
    Rf_protect(x);
    SEXP a = ATTRIB(x);
    SEXP val = NULL;

    R_ProtectWithIndex(a, &api);
    while (a != R_NilValue) {
        SEXP tag = Rf_protect(TAG(a));
        SEXP attr = Rf_protect(CAR(a));
        val = robigo_rtapi_barrier_map(FUN, tag, attr, data);
        Rf_unprotect(2);
        if (val != NULL)
            break;
        a = CDR(a);
        R_Reprotect(a, api);
    }
    Rf_unprotect(2);
    return val;
}

/* R: attrib.c:R_getAttribCount */
R_xlen_t R_getAttribCount(SEXP x)
{
    R_xlen_t n = Rf_xlength(ATTRIB(x));
    return is_list_with_names(x) ? n + 1 : n;
}

/* R: attrib.c:R_getAttribNames */
SEXP R_getAttribNames(SEXP x)
{
    Rf_protect(x);
    SEXP attr = Rf_protect(ATTRIB(x));
    R_xlen_t n = Rf_xlength(attr);
    bool list_with_names = is_list_with_names(x);
    R_xlen_t nval = list_with_names ? n + 1 : n;
    SEXP val = Rf_protect(Rf_allocVector(STRSXP, nval));
    for (R_xlen_t i = 0; i < n; i++) {
        SEXP tag = TAG(attr);
        if (RB_TYPE(tag) != SYMSXP)
            robigo_rtapi_error("bad attribute tag");
        SET_STRING_ELT(val, i, PRINTNAME(tag));
        attr = CDR(attr);
    }
    if (list_with_names)
        SET_STRING_ELT(val, n, PRINTNAME(R_NamesSymbol));
    Rf_unprotect(3);
    return val;
}

/* R: attrib.c:R_hasAttrib */
bool R_hasAttrib(SEXP x, SEXP name)
{
    Rf_protect(x);
    if (Rf_isScalarString(name))
        name = Rf_installTrChar(STRING_ELT(name, 0));
    if (!Rf_isSymbol(name)) {
        Rf_unprotect(1);
        robigo_rtapi_error("'name' is not a symbol or a scalar string");
    }
    if (name == R_NamesSymbol && is_list_with_names(x)) {
        Rf_unprotect(1);
        return true;
    }
    SEXP attr = ATTRIB(x);
    while (attr != R_NilValue) {
        if (TAG(attr) == name) {
            Rf_unprotect(1);
            return true;
        }
        attr = CDR(attr);
    }
    Rf_unprotect(1);
    return false;
}

/* R: attrib.c:R_nrow */
R_xlen_t R_nrow(SEXP x)
{
    if (Rf_isDataFrame(x)) {
        // this assumes every data frame has a row.names attribute
        // should eventually dispatch to dim()
        // (getAttrib0: the attribute as stored, compact row names unexpanded)
        SEXP s = R_NilValue;
        for (SEXP a = ATTRIB(x); a != R_NilValue; a = CDR(a))
            if (TAG(a) == R_RowNamesSymbol) {
                s = CAR(a);
                MARK_NOT_MUTABLE(s);
                break;
            }
        if (Rf_isInteger(s) && LENGTH(s) == 2 && INTEGER(s)[0] == NA_INTEGER)
            return abs(INTEGER(s)[1]);
        else
            return Rf_length(s);
    }
    else return Rf_nrows(x);
}

/* R: attrib.c:R_ncol */
R_xlen_t R_ncol(SEXP x)
{
    if (Rf_isDataFrame(x))
        // this assumes every data frame is a VECSXP
        // should eventually dispatch to dim()
        return Rf_length(x);
    else
        return Rf_ncols(x);
}

void R_ReleaseFromMSet(SEXP x, SEXP mset)
{
    if (x == R_NilValue || RB_TYPE(x) == SYMSXP)
        return; /* not preserved */
    checkMSet(mset);
    SEXP store = CAR(mset);
    if (store == R_NilValue)
        return; /* not preserved */
    int *n = INTEGER(CDR(mset));
    for (R_xlen_t i = (*n) - 1; i >= 0; i--) {
        if (VECTOR_ELT(store, i) == x) {
            for (; i < (*n) - 1; i++)
                SET_VECTOR_ELT(store, i, VECTOR_ELT(store, i + 1));
            SET_VECTOR_ELT(store, i, R_NilValue);
            (*n)--;
            return;
        }
    }
    /* not preserved */
}

/* ---- utils.so C API / internal helpers -------------------------------- */

/* R: memory.c:IS_ASCII, IS_UTF8, ENC_KNOWN, IS_CACHED, DDVAL */
int IS_ASCII(SEXP x) { return (RB_GP(x) & ROBIGO_GP_CHAR_ASCII) != 0; }
int IS_UTF8(SEXP x) { return (RB_GP(x) & ROBIGO_GP_CHAR_UTF8) != 0; }
int ENC_KNOWN(SEXP x) { return (RB_GP(x) & (ROBIGO_GP_CHAR_LATIN1 | ROBIGO_GP_CHAR_UTF8)) != 0; }
int IS_CACHED(SEXP x) { return (RB_GP(x) & ROBIGO_GP_CHAR_CACHED) != 0; }
int DDVAL(SEXP x) { return (RB_GP(x) & ROBIGO_GP_SYM_DDVAL) != 0; }

/* R: sysutils.c:CHECK_CHARSXP, getCharCE, charIsASCII — read-only header-bit
 * queries, safe to call from OpenMP worker threads without an attached isolate. */
const char *R_typeToChar(SEXP x);

static __attribute__((cold, noreturn)) void check_charsxp_error(const char *fun, SEXP x)
{
    char buf[256];
    snprintf(buf, sizeof buf, "'%s' must be called on a CHARSXP, but got '%s'", fun, R_typeToChar(x));
    robigo_rtapi_error(buf);
}

cetype_t Rf_getCharCE(SEXP x)
{
    if (RB_TYPE(x) != CHARSXP)
        check_charsxp_error("getCharCE", x);
    unsigned short gp = RB_GP(x);
    if (gp & ROBIGO_GP_CHAR_UTF8)
        return CE_UTF8;
    if (gp & ROBIGO_GP_CHAR_LATIN1)
        return CE_LATIN1;
    if (gp & ROBIGO_GP_CHAR_BYTES)
        return CE_BYTES;
    return CE_NATIVE;
}

Rboolean Rf_charIsASCII(SEXP x)
{
    if (RB_TYPE(x) != CHARSXP)
        check_charsxp_error("charIsASCII", x);
    return (RB_GP(x) & ROBIGO_GP_CHAR_ASCII) != 0;
}

/* R: memory.c:SET_TYPEOF */
void SET_TYPEOF(SEXP x, int v)
{
    if (RB_TYPE(x) == (unsigned char) v)
        return;
    if ((RB_FLAGS(x) & ROBIGO_FLAG_IMMORTAL) && robigo_rtapi_is_shared(x))
        robigo_rtapi_error("cannot call 'SET_TYPEOF' on a shared immutable object");
    ((unsigned char *) (x))[ROBIGO_HDR_OFF_TYPE] = (unsigned char) v;
}

/* R: Rinlinedfuns.h:listAppend */
SEXP Rf_listAppend(SEXP s, SEXP t)
{
    SEXP r;
    if (s == R_NilValue)
        return t;
    r = s;
    while (CDR(r) != R_NilValue)
        r = CDR(r);
    SETCDR(r, t);
    return s;
}

/* R: util.c:StringBlank */
Rboolean Rf_StringBlank(SEXP x)
{
    if (x == R_NilValue)
        return 1;
    return R_CHAR(x)[0] == '\0';
}

/* R: util.c:isBlankString */
int Ri18n_iswctype(unsigned int wc, unsigned long desc);
unsigned long Ri18n_wctype(const char *name);
size_t Rf_mbrtowc(wchar_t *wc, const char *s, size_t n, mbstate_t *ps);

Rboolean Rf_isBlankString(const char *s)
{
    if (!s)
        return 1;
    const unsigned char *p = (const unsigned char *) s;
    if (robigo_cg && robigo_cg->mbcslocale) {
        unsigned long sp = Ri18n_wctype("space");
        mbstate_t mb;
        memset(&mb, 0, sizeof mb);
        while (*p) {
            wchar_t wc = 0;
            size_t ll = Rf_mbrtowc(&wc, (const char *) p, (size_t) robigo_cg->R_MB_CUR_MAX, &mb);
            if (!ll)
                break;
            if (!Ri18n_iswctype((unsigned int) wc, sp))
                return 0;
            p += ll;
        }
        return 1;
    }
    while (*p) {
        unsigned char c = *p++;
        if (c != ' ' && c != '\t' && c != '\n' && c != '\r' && c != '\v' && c != '\f')
            return 0;
    }
    return 1;
}

/* R: util.c:acopy_string */
char *Rf_acopy_string(const char *in)
{
    if (in && *in) {
        char *out = R_alloc(strlen(in) + 1, sizeof(char));
        strcpy(out, in);
        return out;
    }
    return "";
}

/* R: RBufferUtils.h, memory.c:R_AllocStringBuffer, R_FreeStringBuffer */
typedef struct {
    char *data;
    size_t bufsize;
    size_t defaultSize;
} robigo_string_buffer;

void *R_AllocStringBuffer(size_t blen, robigo_string_buffer *buf)
{
    size_t blen1, bsize = buf->defaultSize;
    if (blen == (size_t) -1)
        robigo_rtapi_error("R_AllocStringBuffer( (size_t)-1 ) is no longer allowed");
    if (blen * sizeof(char) < buf->bufsize)
        return buf->data;
    blen1 = blen = (blen + 1) * sizeof(char);
    if (bsize > 0) {
        blen = (blen / bsize) * bsize;
        if (blen < blen1)
            blen += bsize;
    }
    if (buf->data == NULL) {
        buf->data = (char *) malloc(blen);
        if (buf->data)
            buf->data[0] = '\0';
    } else {
        buf->data = (char *) realloc(buf->data, blen);
    }
    buf->bufsize = blen;
    if (!buf->data) {
        buf->bufsize = 0;
        Rf_error("could not allocate memory (%u %s) in C function 'R_AllocStringBuffer'",
                 (unsigned int) (blen / 1024 / 1024), "Mb");
    }
    return buf->data;
}

void R_FreeStringBuffer(robigo_string_buffer *buf)
{
    if (buf->data != NULL) {
        free(buf->data);
        buf->bufsize = 0;
        buf->data = NULL;
    }
}

/* R: connections.c:Rconn_printf and con->vfprintf */
static inline int robigo_rtapi_conn_write_formatted(void *con, const char *ptr, size_t len) { return RTAPI_HOOK(conn_write_formatted)(con, ptr, len); }

int robigo_rtapi_conn_vfprintf(void *con, const char *format, va_list ap)
{
    char stack_buf[4096];
    va_list ap2;
    va_copy(ap2, ap);
    int n = vsnprintf(stack_buf, sizeof stack_buf, format, ap);
    if (n < 0) {
        va_end(ap2);
        return -1;
    }
    if ((size_t) n < sizeof stack_buf) {
        va_end(ap2);
        return robigo_rtapi_conn_write_formatted(con, stack_buf, (size_t) n);
    }
    /* Use R_alloc + vmax so an R error/interrupt longjmp inside
     * robigo_rtapi_conn_write_formatted never leaks the buffer. */
    void *vmax = vmaxget();
    char *heap_buf = R_alloc((size_t) n + 1, 1);
    int n2 = vsnprintf(heap_buf, (size_t) n + 1, format, ap2);
    va_end(ap2);
    if (n2 < 0) {
        vmaxset(vmax);
        return -1;
    }
    int res = robigo_rtapi_conn_write_formatted(con, heap_buf, (size_t) n2);
    vmaxset(vmax);
    return res;
}

/* Return robigo_rtapi_conn_vfprintf as an opaque pointer so Rust installs it
 * in RconnC::vfprintf without fabricating a target-dependent va_list signature
 * (AAPCS64 passes va_list as a 32-byte struct by value; #1274). */
const void *robigo_rtapi_conn_vfprintf_ptr(void)
{
    int (*fn)(void *, const char *, va_list) = robigo_rtapi_conn_vfprintf;
    return (const void *) fn;
}

int Rconn_printf(void *con, const char *format, ...)
{
    va_list ap;
    va_start(ap, format);
    /* Call con->vfprintf via robigo_rtapi_conn_vfprintf (all robigo connections
     * install robigo_rtapi_conn_vfprintf as their vfprintf method). */
    int res = robigo_rtapi_conn_vfprintf(con, format, ap);
    va_end(ap);
    return res;
}

/* R: Rinterface.h function pointers referenced by utils/src/stubs.c */
static void robigo_no_history(SEXP call, SEXP op, SEXP args, SEXP rho)
{
    (void) call;
    (void) op;
    (void) args;
    (void) rho;
    robigo_rtapi_error("no history mechanism available");
}

SEXP (*ptr_do_dataentry)(SEXP, SEXP, SEXP, SEXP) = NULL;
SEXP (*ptr_do_dataviewer)(SEXP, SEXP, SEXP, SEXP) = NULL;
SEXP (*ptr_do_selectlist)(SEXP, SEXP, SEXP, SEXP) = NULL;
void (*ptr_R_addhistory)(SEXP, SEXP, SEXP, SEXP) = NULL;
void (*ptr_R_loadhistory)(SEXP, SEXP, SEXP, SEXP) = robigo_no_history;
void (*ptr_R_savehistory)(SEXP, SEXP, SEXP, SEXP) = robigo_no_history;

/* ---- Graphics Engine 9-argument trampoline (L8: entry! takes <= 5 int args) ---- */

struct rb_xspline_args {
    int n;
    double *x;
    double *y;
    double *s;
    int open;
    int rep_ends;
    int draw;
    const void *gc;
    void *dd;
};

static inline SEXP robigo_rtapi_ge_xspline(const struct rb_xspline_args *args) { return RTAPI_HOOK(ge_xspline)(args); }

SEXP GEXspline(int n, double *x, double *y, double *s, int open, int repEnds, int draw,
               const void *gc, void *dd)
{
    struct rb_xspline_args a = { n, x, y, s, open, repEnds, draw, gc, dd };
    return robigo_rtapi_ge_xspline(&a);
}
