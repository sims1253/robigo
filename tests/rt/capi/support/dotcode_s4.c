#include <R.h>
#include <Rinternals.h>
#include <R_ext/Rdynload.h>
#include <string.h>
#include <ctype.h>

void c_add_int(int *x, int *n, int *out) {
    int s = 0;
    for (int i = 0; i < *n; i++) s += x[i];
    *out = s;
}

void c_scale_dbl(double *x, int *n, double *k) {
    for (int i = 0; i < *n; i++) x[i] *= *k;
}

void c_flip_lgl(int *x, int *n) {
    for (int i = 0; i < *n; i++) {
        if (x[i] != NA_LOGICAL) x[i] = x[i] ? 0 : 7;
    }
}

void c_inc_raw(unsigned char *x, int *n) {
    for (int i = 0; i < *n; i++) x[i] = (unsigned char)(x[i] + 1);
}

void c_conj_cplx(Rcomplex *z, int *n) {
    for (int i = 0; i < *n; i++) z[i].i = -z[i].i;
}

void c_upper_str(char **s, int *n) {
    for (int i = 0; i < *n; i++) {
        for (char *p = s[i]; *p; p++) *p = (char)toupper((unsigned char)*p);
    }
}

void c_single_dbl(float *x, int *n) {
    for (int i = 0; i < *n; i++) x[i] = x[i] * 2.0f;
}

void c_list_len(SEXP *elts, int *n, int *out) {
    int s = 0;
    for (int i = 0; i < *n; i++) s += Rf_length(elts[i]);
    *out = s;
}

void f_sum_dbl_(double *x, int *n, double *out) {
    double s = 0.0;
    for (int i = 0; i < *n; i++) s += x[i];
    *out = s;
}

void f_upper_str_(char *s) {
    for (char *p = s; *p; p++) *p = (char)toupper((unsigned char)*p);
}

SEXP call_gr_echo(SEXP x) {
    return x;
}

SEXP ext_gr_echo(SEXP args) {
    return CDR(args);
}

/* S4 C API test helpers */
SEXP s4_test_slots(SEXP obj, SEXP name, SEXP val) {
    SEXP has1 = PROTECT(Rf_ScalarLogical(R_has_slot(obj, name)));
    SEXP obj2 = PROTECT(R_do_slot_assign(Rf_shallow_duplicate(obj), name, val));
    SEXP has2 = PROTECT(Rf_ScalarLogical(R_has_slot(obj2, name)));
    SEXP got = PROTECT(R_do_slot(obj2, name));
    SEXP res = PROTECT(Rf_allocVector(VECSXP, 4));
    SET_VECTOR_ELT(res, 0, has1);
    SET_VECTOR_ELT(res, 1, has2);
    SET_VECTOR_ELT(res, 2, got);
    SET_VECTOR_ELT(res, 3, Rf_ScalarLogical(Rf_isS4(obj2)));
    UNPROTECT(5);
    return res;
}

static R_NativePrimitiveArgType c_add_int_types[] = { INTSXP, INTSXP, INTSXP };
static R_NativePrimitiveArgType c_single_types[] = { SINGLESXP, INTSXP };

static const R_CMethodDef CEntries[] = {
    {"c_add_int", (DL_FUNC) &c_add_int, 3, c_add_int_types},
    {"c_scale_dbl", (DL_FUNC) &c_scale_dbl, 3, NULL},
    {"c_flip_lgl", (DL_FUNC) &c_flip_lgl, 2, NULL},
    {"c_inc_raw", (DL_FUNC) &c_inc_raw, 2, NULL},
    {"c_conj_cplx", (DL_FUNC) &c_conj_cplx, 2, NULL},
    {"c_upper_str", (DL_FUNC) &c_upper_str, 2, NULL},
    {"c_single_dbl", (DL_FUNC) &c_single_dbl, 2, c_single_types},
    {"c_list_len", (DL_FUNC) &c_list_len, 3, NULL},
    {NULL, NULL, 0, NULL}
};

static const R_FortranMethodDef FortranEntries[] = {
    {"f_sum_dbl", (DL_FUNC) &f_sum_dbl_, 3, NULL},
    {"f_upper_str", (DL_FUNC) &f_upper_str_, 1, NULL},
    {NULL, NULL, 0, NULL}
};

static const R_CallMethodDef CallEntries[] = {
    {"call_gr_echo", (DL_FUNC) &call_gr_echo, 1},
    {"s4_test_slots", (DL_FUNC) &s4_test_slots, 3},
    {NULL, NULL, 0}
};

static const R_ExternalMethodDef ExternalEntries[] = {
    {"ext_gr_echo", (DL_FUNC) &ext_gr_echo, -1},
    {NULL, NULL, 0}
};

void R_init_dotcode_s4(DllInfo *dll) {
    R_registerRoutines(dll, CEntries, CallEntries, FortranEntries, ExternalEntries);
    R_useDynamicSymbols(dll, TRUE);
}
