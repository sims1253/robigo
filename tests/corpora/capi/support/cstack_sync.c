// R_CStackLimit set by native code is the limit R's own check uses from
// then on, however the native code reaches R next: (a) returning from
// .Call, (b) evaluating R code with Rf_eval, (c) through R_ToplevelExec,
// (d) returning from an ALTREP method rather than .Call, and returning
// from each other native route: (f) .External, (g) .External2, (h) .C,
// (i) .Fortran, (j) a routine another package exports with
// R_RegisterCCallable, reached through R_GetCCallable inside a .Call. rJava lowers the
// limit inside a .Call after the JVM adds guard pages (src/init.c).
#include <stdint.h>
#include <R.h>
#include <Rinternals.h>
#include <R_ext/Altrep.h>
#include <R_ext/Rdynload.h>

// declared the way rJava's init.c declares it
extern uintptr_t R_CStackLimit;

static uintptr_t lim_of(SEXP lim) {
    double d = asReal(lim);
    if (ISNA(d)) return (uintptr_t) -1;
    if (d < 0 || d > (double) UINTPTR_MAX) error("limit out of range");
    return (uintptr_t) d;
}

static SEXP lim_sexp(uintptr_t l) {
    return ScalarReal(l == (uintptr_t) -1 ? NA_REAL : (double) l);
}

// (a) set the limit and return the old one
SEXP cs_set(SEXP lim) {
    uintptr_t old = R_CStackLimit;
    R_CStackLimit = lim_of(lim);
    return lim_sexp(old);
}

// (b) set the limit, evaluate expr in rho, restore the limit
SEXP cs_eval(SEXP lim, SEXP expr, SEXP rho) {
    uintptr_t old = R_CStackLimit;
    R_CStackLimit = lim_of(lim);
    SEXP ans = eval(expr, rho);
    R_CStackLimit = old;
    return ans;
}

// (c) the same through R_ToplevelExec
struct cs_top { SEXP expr, rho, ans; };

static void cs_top_fn(void *p) {
    struct cs_top *t = p;
    t->ans = eval(t->expr, t->rho);
    R_PreserveObject(t->ans);
}

SEXP cs_toplevel(SEXP lim, SEXP expr, SEXP rho) {
    uintptr_t old = R_CStackLimit;
    R_CStackLimit = lim_of(lim);
    struct cs_top t = { expr, rho, R_NilValue };
    Rboolean ok = R_ToplevelExec(cs_top_fn, &t);
    R_CStackLimit = old;
    if (!ok) error("R_ToplevelExec failed");
    R_ReleaseObject(t.ans);
    return t.ans;
}

// (d) an ALTREP integer vector of length 1 whose Length method sets the
// limit to the one its data holds
static R_altrep_class_t cs_class;

static R_xlen_t cs_Length(SEXP x) {
    R_CStackLimit = lim_of(R_altrep_data1(x));
    return 1;
}

static int cs_Elt(SEXP x, R_xlen_t i) { return 1; }

SEXP cs_altrep(SEXP lim) {
    return R_new_altrep(cs_class, lim, R_NilValue);
}

// (f) .External: set the limit to the first argument's
SEXP cs_set_ext(SEXP args) {
    R_CStackLimit = lim_of(CADR(args));
    return R_NilValue;
}

// (g) .External2
SEXP cs_set_ext2(SEXP call, SEXP op, SEXP args, SEXP rho) {
    R_CStackLimit = lim_of(CADR(args));
    return R_NilValue;
}

// (h) .C and (i) .Fortran: the limit as a double
void cs_set_c(double *lim) {
    R_CStackLimit = ISNA(*lim) ? (uintptr_t) -1 : (uintptr_t) *lim;
}

void cs_set_f(double *lim) {
    R_CStackLimit = ISNA(*lim) ? (uintptr_t) -1 : (uintptr_t) *lim;
}

// (j) the exported routine, and a .Call that reaches it the way another
// package would
static void cs_set_cc(uintptr_t lim) {
    R_CStackLimit = lim;
}

SEXP cs_via_ccallable(SEXP lim) {
    void (*fn)(uintptr_t) = (void (*)(uintptr_t)) R_GetCCallable("cstack_sync", "cs_set_cc");
    fn(lim_of(lim));
    return R_NilValue;
}

static const R_CMethodDef cmethods[] = {
    {"cs_set_c", (DL_FUNC) &cs_set_c, 1},
    {NULL, NULL, 0}
};

static const R_FortranMethodDef fmethods[] = {
    {"cs_set_f", (DL_FUNC) &cs_set_f, 1},
    {NULL, NULL, 0}
};

static const R_ExternalMethodDef externals[] = {
    {"cs_set_ext", (DL_FUNC) &cs_set_ext, -1},
    {"cs_set_ext2", (DL_FUNC) &cs_set_ext2, -1},
    {NULL, NULL, 0}
};

static const R_CallMethodDef calls[] = {
    {"cs_set", (DL_FUNC) &cs_set, 1},
    {"cs_eval", (DL_FUNC) &cs_eval, 3},
    {"cs_toplevel", (DL_FUNC) &cs_toplevel, 3},
    {"cs_altrep", (DL_FUNC) &cs_altrep, 1},
    {"cs_via_ccallable", (DL_FUNC) &cs_via_ccallable, 1},
    {NULL, NULL, 0}
};

void R_init_cstack_sync(DllInfo *dll) {
    R_registerRoutines(dll, cmethods, calls, fmethods, externals);
    R_RegisterCCallable("cstack_sync", "cs_set_cc", (DL_FUNC) &cs_set_cc);
    cs_class = R_make_altinteger_class("cs_limit", "cstack_sync", dll);
    R_set_altrep_Length_method(cs_class, cs_Length);
    R_set_altinteger_Elt_method(cs_class, cs_Elt);
}
