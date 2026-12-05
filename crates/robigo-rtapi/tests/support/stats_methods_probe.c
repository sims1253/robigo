/* C probe for M5 Wave 2c-prep: exercises nmath + RNG, linpack, appl
 * (optim/lbfgsb/uncmin/integrate), sort, and stats/methods runtime C API
 * exports against robigo-rt's headers. */

#define R_NO_REMAP
#define USE_BASE_R_SUPPORT
#include <math.h>
#include <stdbool.h>
#include <string.h>

#include <R.h>
#include <Rinternals.h>
#include <Rmath.h>
#include <R_ext/Applic.h>
#include <R_ext/Linpack.h>
#include <R_ext/Utils.h>
#include <R_ext/Rdynload.h>

/* Internal symbols from robigo-rt's Defn.h / Rinternals.h */
extern double Rf_pythag(double, double);
extern double F77_NAME(d1mach)(int *);
extern int robigo_rtapi_num_math_threads(void);
#define R_num_math_threads (robigo_rtapi_num_math_threads())
extern int IS_LONG_VEC(SEXP);
extern int IS_S4_OBJECT(SEXP);
extern SEXP Rf_allocLang(int);
extern SEXP Rf_mkFalse(void);
extern SEXP R_getS4DataSlot(SEXP, SEXPTYPE);
extern SEXP Rf_findVarInFrame(SEXP, SEXP);
extern SEXP Rf_NewEnvironment(SEXP, SEXP, SEXP);
extern SEXP R_ParentEnv(SEXP);
typedef struct { SEXP cell; } R_varloc_t;
extern R_varloc_t R_findVarLocInFrame(SEXP, SEXP);
extern int R_GetVarLocMISSING(R_varloc_t);
extern SEXP Rf_substitute(SEXP, SEXP);
extern SEXP Rf_deparse1(SEXP, bool, int);
extern SEXP Rf_deparse1line(SEXP, bool);
extern void Rf_copyMostAttribNoTs(SEXP, SEXP);
extern const char *Rf_EncodeChar(SEXP);
extern const char *getPRIMNAME(SEXP);
extern const char *R_typeToChar(SEXP);

/* ---- 1. nmath + special functions -------------------------------------- */

SEXP probe_nmath(void) {
    SEXP out = PROTECT(Rf_allocVector(REALSXP, 32));
    double *p = REAL(out);
    int k = 0;

    p[k++] = Rf_dnorm4(0.5, 0.0, 1.0, 0);
    p[k++] = Rf_pnorm5(1.96, 0.0, 1.0, 1, 0);
    p[k++] = Rf_qnorm5(0.975, 0.0, 1.0, 1, 0);
    p[k++] = Rf_dbeta(0.3, 2.0, 5.0, 0);
    p[k++] = Rf_pbeta(0.3, 2.0, 5.0, 1, 0);
    p[k++] = Rf_qbeta(0.5, 2.0, 5.0, 1, 0);
    p[k++] = Rf_dbinom(3.0, 10.0, 0.4, 0);
    p[k++] = Rf_pbinom(3.0, 10.0, 0.4, 1, 0);
    p[k++] = Rf_qbinom(0.5, 10.0, 0.4, 1, 0);
    p[k++] = Rf_dgamma(2.0, 3.0, 1.5, 0);
    p[k++] = Rf_pgamma(2.0, 3.0, 1.5, 1, 0);
    p[k++] = Rf_qgamma(0.5, 3.0, 1.5, 1, 0);
    p[k++] = Rf_dt(1.5, 10.0, 0);
    p[k++] = Rf_pt(1.5, 10.0, 1, 0);
    p[k++] = Rf_qt(0.95, 10.0, 1, 0);
    p[k++] = Rf_dpois(4.0, 3.5, 0);
    p[k++] = Rf_ppois(4.0, 3.5, 1, 0);
    p[k++] = Rf_qpois(0.7, 3.5, 1, 0);
    p[k++] = Rf_ptukey(3.5, 1.0, 4.0, 12.0, 1, 0);
    p[k++] = Rf_dsignrank(10.0, 8.0, 0);
    p[k++] = Rf_dwilcox(5.0, 4.0, 5.0, 0);
    signrank_free();
    wilcox_free();

    p[k++] = Rf_choose(10.0, 3.0);
    p[k++] = Rf_lbeta(2.5, 3.5);
    p[k++] = Rf_gammafn(5.0);
    p[k++] = Rf_digamma(2.5);
    p[k++] = Rf_trigamma(2.5);
    p[k++] = Rf_psigamma(2.5, 2.0);
    p[k++] = Rf_bessel_j(2.0, 1.0);
    p[k++] = Rf_bessel_y(2.0, 1.0);
    p[k++] = Rf_bessel_i(2.0, 1.0, 1.0);
    p[k++] = Rf_bessel_k(2.0, 1.0, 1.0);
    p[k++] = Rf_log1pexp(1.5) + Rf_log1pmx(0.25) + Rf_lgamma1p(0.5)
             + Rf_fround(3.14159, 2.0) + Rf_pythag(3.0, 4.0);

    UNPROTECT(1);
    return out;
}

/* ---- 2. RNG C API ------------------------------------------------------ */

SEXP probe_rng(void) {
    SEXP out = PROTECT(Rf_allocVector(REALSXP, 8));
    double *p = REAL(out);

    GetRNGstate();
    p[0] = unif_rand();
    p[1] = norm_rand();
    p[2] = exp_rand();
    p[3] = R_unif_index(100.0);
    p[4] = Rf_rnorm(10.0, 2.0);
    double probs[3] = {0.2, 0.5, 0.3};
    int rN[3] = {0, 0, 0};
    Rf_rmultinom(100, probs, 3, rN);
    p[5] = (double)rN[0];
    p[6] = (double)rN[1];
    p[7] = (double)rN[2];
    PutRNGstate();

    UNPROTECT(1);
    return out;
}

/* ---- 3. LINPACK + d1mach + findInterval -------------------------------- */

SEXP probe_linpack(void) {
    /* Fit y = 1 + 2*x on x = (1, 2, 3, 4), y = (3, 5, 7, 9) using dqrls_. */
    double x[8] = {1.0, 1.0, 1.0, 1.0, 1.0, 2.0, 3.0, 4.0};
    double y[4] = {3.0, 5.0, 7.0, 9.0};
    double b[2] = {0.0, 0.0};
    double rsd[4] = {0.0};
    double qty[4] = {0.0};
    double qraux[2] = {0.0};
    double work[4] = {0.0};
    int jpvt[2] = {1, 2};
    int n = 4, p = 2, ny = 1, k = 0;
    double tol = 1e-7;
    F77_CALL(dqrls)(x, &n, &p, y, &ny, &tol, b, rsd, qty, &k, jpvt, qraux, work);

    /* Cholesky of [[4, 2], [2, 5]] via dpofa_ + dtrsl_. */
    double a[4] = {4.0, 2.0, 2.0, 5.0};
    int lda = 2, m = 2, info = 0;
    F77_CALL(dpofa)(a, &lda, &m, &info);

    /* SVD of 3x2 matrix [[1, 0], [0, 2], [0, 0]] via dsvdc_. */
    double sx[6] = {1.0, 0.0, 0.0, 0.0, 2.0, 0.0};
    double s[2] = {0.0}, e[2] = {0.0}, u[9] = {0.0}, v[4] = {0.0}, sw[3] = {0.0};
    int sn = 3, sp = 2, job = 11, sinfo = 0;
    F77_CALL(dsvdc)(sx, &sn, &sn, &sp, s, e, u, &sn, v, &sp, sw, &job, &sinfo);

    /* findInterval */
    double xt[4] = {1.0, 2.0, 3.0, 4.0};
    int mflag = 0;
    int idx = findInterval(xt, 4, 2.5, FALSE, FALSE, 1, &mflag);

    /* d1mach */
    int i4 = 4;
    double eps = F77_CALL(d1mach)(&i4);

    SEXP out = PROTECT(Rf_allocVector(REALSXP, 8));
    double *r = REAL(out);
    r[0] = b[0]; /* 1.0 */
    r[1] = b[1]; /* 2.0 */
    r[2] = (double)k; /* 2 */
    r[3] = a[0]; /* sqrt(4) = 2.0 */
    r[4] = s[0]; /* 2.0 */
    r[5] = s[1]; /* 1.0 */
    r[6] = (double)idx; /* 2 */
    r[7] = eps; /* DBL_EPSILON */
    UNPROTECT(1);
    return out;
}

/* ---- 4. appl: optim / lbfgsb / uncmin / integrate ---------------------- */

static double rosen_f(int n, double *par, void *ex) {
    (void)n; (void)ex;
    double x = par[0], y = par[1];
    double t1 = 1.0 - x;
    double t2 = y - x * x;
    return t1 * t1 + 100.0 * t2 * t2;
}

static void rosen_g(int n, double *par, double *gr, void *ex) {
    (void)n; (void)ex;
    double x = par[0], y = par[1];
    gr[0] = -2.0 * (1.0 - x) - 400.0 * x * (y - x * x);
    gr[1] = 200.0 * (y - x * x);
}

static void rosen_uncmin(int n, double *x, double *f, void *state) {
    *f = rosen_f(n, x, state);
}

static void quad_f(int n, double *x, double *f, void *state) {
    (void)n; (void)state;
    *f = x[0] * x[0] + 3.0 * x[0] * x[1] + 5.0 * x[1] * x[1];
}

static void sin_vec(double *x, int n, void *ex) {
    (void)ex;
    for (int i = 0; i < n; i++) x[i] = sin(x[i]);
}

static void exp_neg_vec(double *x, int n, void *ex) {
    (void)ex;
    for (int i = 0; i < n; i++) x[i] = exp(-x[i]);
}

SEXP probe_appl(void) {
    SEXP out = PROTECT(Rf_allocVector(REALSXP, 16));
    double *r = REAL(out);
    int k = 0;

    /* 1. Nelder-Mead */
    double b0[2] = {-1.2, 1.0}, x0[2] = {0.0}, fmin = 0.0;
    int fail = 0, fncount = 0, grcount = 0;
    nmmin(2, b0, x0, &fmin, rosen_f, &fail, -1e30, 1e-10, NULL, 1.0, 0.5, 2.0, 0, &fncount, 1000);
    r[k++] = x0[0];
    r[k++] = x0[1];

    /* 2. BFGS (vmmin) */
    double x1[2] = {-1.2, 1.0};
    int mask[2] = {1, 1};
    vmmin(2, x1, &fmin, rosen_f, rosen_g, 200, 0, mask, -1e30, 1e-10, 10, NULL, &fncount, &grcount, &fail);
    r[k++] = x1[0];
    r[k++] = x1[1];

    /* 3. CG (cgmin, Polak-Ribiere type=2) */
    double b2[2] = {-1.2, 1.0}, x2[2] = {0.0};
    cgmin(2, b2, x2, &fmin, rosen_f, rosen_g, &fail, -1e30, 1e-10, NULL, 2, 0, &fncount, &grcount, 500);
    r[k++] = x2[0];
    r[k++] = x2[1];

    /* 4. L-BFGS-B */
    double x3[2] = {-1.2, 1.0};
    double lo[2] = {-2.0, -2.0}, hi[2] = {2.0, 2.0};
    int nbd[2] = {2, 2};
    char msg[60] = {0};
    lbfgsb(2, 5, x3, lo, hi, nbd, &fmin, rosen_f, rosen_g, &fail, NULL, 1e7, 0.0, &fncount, &grcount, 200, msg, 0, 10);
    r[k++] = x3[0];
    r[k++] = x3[1];

    /* 5. optif9 (uncmin) */
    double x4[2] = {-1.2, 1.0}, xpls[2] = {0.0}, gpls[2] = {0.0}, typsiz[2] = {1.0, 1.0};
    double a[4] = {0.0}, wrk[16] = {0.0};
    int itrmcd = 0, itncnt = 0, msg_u = 0;
    optif9(2, 2, x4, rosen_uncmin, NULL, NULL, NULL, typsiz, 1.0, 1, 0, &msg_u, -1, 100, 0, 0,
           -1.0, 1e-6, 1000.0, 1e-6, xpls, &fmin, gpls, &itrmcd, a, wrk, &itncnt);
    r[k++] = xpls[0];
    r[k++] = xpls[1];

    /* 6. fdhess of x^2 + 3xy + 5y^2 -> upper triangle [[2, 3], [., 10]] */
    double qx[2] = {1.0, 2.0}, qf = 27.0, h[4] = {0.0};
    double sx[2] = {1.0, 1.0}, w1[2] = {0.0}, w2[2] = {0.0};
    fdhess(2, qx, qf, quad_f, NULL, h, 2, w1, w2, 12, sx);
    r[k++] = h[0]; /* 2.0 */
    r[k++] = h[2]; /* 3.0 (upper triangle h[0 + 1*2]) */
    r[k++] = h[3]; /* 10.0 */

    /* 7. Rdqags: integral_0^pi sin(x) dx = 2 */
    double a_int = 0.0, b_int = M_PI, epsabs = 1e-8, epsrel = 1e-8;
    double result = 0.0, abserr = 0.0;
    int neval = 0, ier = 0, limit = 100, lenw = 400, last = 0;
    int iwork[100];
    double work[400];
    Rdqags(sin_vec, NULL, &a_int, &b_int, &epsabs, &epsrel, &result, &abserr, &neval, &ier, &limit, &lenw, &last, iwork, work);
    r[k++] = result;

    /* 8. Rdqagi: integral_0^Inf exp(-x) dx = 1 */
    double bound = 0.0;
    int inf = 1;
    Rdqagi(exp_neg_vec, NULL, &bound, &inf, &epsabs, &epsrel, &result, &abserr, &neval, &ier, &limit, &lenw, &last, iwork, work);
    r[k++] = result;

    /* 9. samin (smoke check) */
    double x5[2] = {0.5, 0.5};
    GetRNGstate();
    samin(2, x5, &fmin, rosen_f, 500, 10, 10.0, 0, NULL);
    PutRNGstate();
    r[k++] = fmin;

    UNPROTECT(1);
    return out;
}

/* ---- 5. sort exports --------------------------------------------------- */

SEXP probe_sort(void) {
    int iv[5] = {5, 1, 4, 2, 3};
    R_isort(iv, 5);

    double rv[5] = {3.5, 1.5, 5.5, 2.5, 4.5};
    int idx[5] = {1, 2, 3, 4, 5};
    rsort_with_index(rv, idx, 5);

    double rev[4] = {1.0, 4.0, 2.0, 3.0};
    int ridx[4] = {1, 2, 3, 4};
    revsort(rev, ridx, 4);

    double pv[5] = {50.0, 10.0, 40.0, 20.0, 30.0};
    Rf_rPsort(pv, 5, 2); /* 0-based index 2 -> median 30.0 */

    SEXP out = PROTECT(Rf_allocVector(REALSXP, 8));
    double *r = REAL(out);
    r[0] = (double)iv[0]; /* 1 */
    r[1] = (double)iv[4]; /* 5 */
    r[2] = rv[0]; /* 1.5 */
    r[3] = (double)idx[0]; /* 2 */
    r[4] = rev[0]; /* 4.0 */
    r[5] = (double)ridx[0]; /* 2 */
    r[6] = pv[2]; /* 30.0 */
    r[7] = (double)R_num_math_threads;
    UNPROTECT(1);
    return out;
}

/* ---- 6. stats/methods runtime helpers ---------------------------------- */

static void dummy_fn(void) {}

SEXP probe_runtime_helpers(SEXP env, SEXP expr, SEXP vec, SEXP prim) {
    SEXP out = PROTECT(Rf_allocVector(VECSXP, 10));

    /* 0: R_getS4DataSlot with ty > 255 must return R_NilValue */
    SET_VECTOR_ELT(out, 0, R_getS4DataSlot(vec, 256u + REALSXP));

    /* 1: Rf_allocLang(3) + Rf_deparse1line(bool) */
    SEXP lang = PROTECT(Rf_allocLang(3));
    SETCAR(lang, Rf_install("+"));
    SETCADR(lang, Rf_ScalarInteger(1));
    SETCADDR(lang, Rf_ScalarInteger(2));
    SET_VECTOR_ELT(out, 1, Rf_deparse1line(lang, false));
    UNPROTECT(1);

    /* 2: Rf_mkFalse() allocates fresh vector + IS_LONG_VEC(vec) */
    SEXP fval1 = PROTECT(Rf_mkFalse());
    SEXP fval2 = PROTECT(Rf_mkFalse());
    SET_VECTOR_ELT(out, 2, Rf_ScalarLogical(LOGICAL(fval1)[0] == 0 && fval1 != fval2 && IS_LONG_VEC(vec) == 0));
    UNPROTECT(2);

    /* 3: Rf_NewEnvironment + R_ParentEnv + Rf_findVarInFrame + R_findVarLocInFrame + R_GetVarLocMISSING */
    SEXP names = PROTECT(Rf_cons(R_NilValue, R_NilValue));
    SET_TAG(names, Rf_install("a"));
    SEXP vals = PROTECT(Rf_cons(Rf_ScalarInteger(77), R_NilValue));
    SEXP ne = PROTECT(Rf_NewEnvironment(names, vals, env));
    SEXP found = Rf_findVarInFrame(ne, Rf_install("a"));
    R_varloc_t vl = R_findVarLocInFrame(ne, Rf_install("a"));
    int miss = R_GetVarLocMISSING(vl);
    int same_parent = (R_ParentEnv(ne) == env);
    SET_VECTOR_ELT(out, 3, Rf_ScalarInteger(Rf_asInteger(found) + same_parent * 100 + miss * 1000));
    UNPROTECT(3);

    /* 4: Rf_substitute(expr, env) */
    SEXP sub = PROTECT(Rf_substitute(expr, env));
    SET_VECTOR_ELT(out, 4, Rf_deparse1(sub, false, 0));
    UNPROTECT(1);

    /* 5: Rf_duplicated(vec, FALSE) */
    SET_VECTOR_ELT(out, 5, Rf_duplicated(vec, FALSE));

    /* 6: getPRIMNAME(prim) */
    SET_VECTOR_ELT(out, 6, Rf_mkString(getPRIMNAME(prim)));

    /* 7: R_typeToChar(REALSXP) */
    SET_VECTOR_ELT(out, 7, Rf_mkString(R_typeToChar(vec)));

    /* 8: Rf_allocS4Object() + IS_S4_OBJECT */
    SEXP s4 = PROTECT(Rf_allocS4Object());
    SET_VECTOR_ELT(out, 8, Rf_ScalarLogical(IS_S4_OBJECT(s4) != 0));
    UNPROTECT(1);

    /* 9: R_MakeExternalPtrFn */
    SEXP ep = PROTECT(R_MakeExternalPtrFn((DL_FUNC)dummy_fn, R_NilValue, R_NilValue));
    SET_VECTOR_ELT(out, 9, Rf_ScalarLogical(TYPEOF(ep) == EXTPTRSXP && R_ExternalPtrAddrFn(ep) == (DL_FUNC)dummy_fn));
    UNPROTECT(1);

    UNPROTECT(1);
    return out;
}

SEXP probe_review_fixes(SEXP ts_sole, SEXP ts_multi) {
    SEXP out = PROTECT(Rf_allocVector(VECSXP, 4));

    /* 0: Rf_copyMostAttribNoTs strips sole "ts" class and clears OBJECT bit */
    SEXP dst1 = PROTECT(Rf_allocVector(REALSXP, 2));
    Rf_copyMostAttribNoTs(ts_sole, dst1);
    SET_VECTOR_ELT(out, 0, Rf_ScalarLogical(!Rf_isObject(dst1) && Rf_getAttrib(dst1, R_ClassSymbol) == R_NilValue));
    UNPROTECT(1);

    /* 1: Rf_copyMostAttribNoTs strips "ts" from c("foo", "ts") keeping "foo" */
    SEXP dst2 = PROTECT(Rf_allocVector(REALSXP, 2));
    Rf_copyMostAttribNoTs(ts_multi, dst2);
    SEXP cl2 = Rf_getAttrib(dst2, R_ClassSymbol);
    SET_VECTOR_ELT(out, 1, Rf_ScalarLogical(
        Rf_isObject(dst2) && TYPEOF(cl2) == STRSXP && Rf_length(cl2) == 1 &&
        strcmp(CHAR(STRING_ELT(cl2, 0)), "foo") == 0));
    UNPROTECT(1);

    /* 2: Rf_pnorm_both writes NaN to both cum and ccum even when i_tail == 0 */
    double cum = 1.0, ccum = 2.0;
    Rf_pnorm_both(R_NaN, &cum, &ccum, 0, 0);
    SET_VECTOR_ELT(out, 2, Rf_ScalarLogical(ISNAN(cum) && ISNAN(ccum)));

    /* 3: R_num_math_threads reads live per-isolate value */
    SET_VECTOR_ELT(out, 3, Rf_ScalarInteger(R_num_math_threads));

    UNPROTECT(1);
    return out;
}

static const R_CallMethodDef CallEntries[] = {
    {"probe_nmath", (DL_FUNC) &probe_nmath, 0},
    {"probe_rng", (DL_FUNC) &probe_rng, 0},
    {"probe_linpack", (DL_FUNC) &probe_linpack, 0},
    {"probe_appl", (DL_FUNC) &probe_appl, 0},
    {"probe_sort", (DL_FUNC) &probe_sort, 0},
    {"probe_runtime_helpers", (DL_FUNC) &probe_runtime_helpers, 4},
    {"probe_review_fixes", (DL_FUNC) &probe_review_fixes, 2},
    {NULL, NULL, 0}
};

void R_init_stats_methods_probe(DllInfo *dll) {
    R_registerRoutines(dll, NULL, CallEntries, NULL, NULL);
    R_useDynamicSymbols(dll, FALSE);
}
