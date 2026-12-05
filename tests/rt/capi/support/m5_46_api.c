/* M5 wave 1: GNU R 4.6.2 C API tests (resizable vectors, binding types,
 * dots API, R_mapAttrib/R_getAttribCount/R_getAttribNames/R_hasAttrib,
 * namespaces, closures, allocation/scalar helpers, element accessors,
 * and numeric leaves). */
#include <string.h>
#include <R.h>
#include <Rinternals.h>

/* Declared directly rather than via <Rmath.h> (generated at configure time,
 * absent from GNU R's raw src/include used by scripts/rt-capi-build.sh). */
extern double R_pow(double x, double y);
extern double R_pow_di(double x, int n);
extern double Rf_fmin2(double x, double y);
extern double Rf_fmax2(double x, double y);
extern int Rf_imin2(int x, int y);

/* ---- Resizable vectors -------------------------------------------------- */

SEXP rt_m5_resizable(void)
{
    SEXP v = PROTECT(R_allocResizableVector(INTSXP, 5));
    int r0 = R_isResizable(v);
    int m0 = (int) R_maxLength(v);
    for (int i = 0; i < 5; i++)
        SET_INTEGER_ELT(v, i, (i + 1) * 10);
    R_resizeVector(v, 3);
    int l1 = LENGTH(v);
    int m1 = (int) R_maxLength(v);
    R_resizeVector(v, 5);
    int l2 = LENGTH(v);

    /* Shrink a list (clears dropped pointer slots) */
    SEXP lst = PROTECT(R_allocResizableVector(VECSXP, 3));
    SET_VECTOR_ELT(lst, 0, ScalarInteger(1));
    SET_VECTOR_ELT(lst, 1, ScalarInteger(2));
    SET_VECTOR_ELT(lst, 2, ScalarInteger(3));
    R_resizeVector(lst, 1);

    /* duplicateAsResizable */
    SEXP src = PROTECT(allocVector(REALSXP, 2));
    SET_REAL_ELT(src, 0, 1.5);
    SET_REAL_ELT(src, 1, 2.5);
    int src_res = R_isResizable(src);
    SEXP dup = PROTECT(R_duplicateAsResizable(src));
    int dup_res = R_isResizable(dup);
    R_resizeVector(dup, 1);

    const char *nms[] = {"is_res", "max0", "len1", "max1", "len2", "v", "lst", "src_res", "dup_res", "dup", ""};
    SEXP out = PROTECT(mkNamed(VECSXP, nms));
    SET_VECTOR_ELT(out, 0, ScalarLogical(r0));
    SET_VECTOR_ELT(out, 1, ScalarInteger(m0));
    SET_VECTOR_ELT(out, 2, ScalarInteger(l1));
    SET_VECTOR_ELT(out, 3, ScalarInteger(m1));
    SET_VECTOR_ELT(out, 4, ScalarInteger(l2));
    SET_VECTOR_ELT(out, 5, v);
    SET_VECTOR_ELT(out, 6, lst);
    SET_VECTOR_ELT(out, 7, ScalarLogical(src_res));
    SET_VECTOR_ELT(out, 8, ScalarLogical(dup_res));
    SET_VECTOR_ELT(out, 9, dup);
    UNPROTECT(5);
    return out;
}

SEXP rt_m5_resize_err(SEXP x, SEXP n)
{
    R_resizeVector(x, (R_xlen_t) asInteger(n));
    return R_NilValue;
}

/* ---- Binding types & environment bindings ------------------------------- */

SEXP rt_m5_bindings(SEXP env, SEXP expr, SEXP active_fn)
{
    SEXP s_val = install("b_val");
    SEXP s_del = install("b_del");
    SEXP s_frc = install("b_frc");
    SEXP s_mis = install("b_mis");
    SEXP s_act = install("b_act");
    SEXP s_unb = install("b_unb");

    defineVar(s_val, ScalarInteger(42), env);
    R_MakeDelayedBinding(s_del, expr, env, env);
    R_MakeForcedBinding(s_frc, expr, ScalarInteger(99), env);
    R_MakeMissingBinding(s_mis, env);
    R_MakeActiveBinding(s_act, active_fn, env);

    SEXP types = PROTECT(allocVector(INTSXP, 6));
    SET_INTEGER_ELT(types, 0, (int) R_GetBindingType(s_unb, env));
    SET_INTEGER_ELT(types, 1, (int) R_GetBindingType(s_val, env));
    SET_INTEGER_ELT(types, 2, (int) R_GetBindingType(s_mis, env));
    SET_INTEGER_ELT(types, 3, (int) R_GetBindingType(s_del, env));
    SET_INTEGER_ELT(types, 4, (int) R_GetBindingType(s_frc, env));
    SET_INTEGER_ELT(types, 5, (int) R_GetBindingType(s_act, env));

    R_LockBinding(s_val, env);
    int locked1 = R_BindingIsLocked(s_val, env);
    R_unLockBinding(s_val, env);
    int locked2 = R_BindingIsLocked(s_val, env);
    int active1 = R_BindingIsActive(s_act, env);
    int exists1 = R_existsVarInFrame(env, s_val);
    R_removeVarFromFrame(s_val, env);
    int exists2 = R_existsVarInFrame(env, s_val);
    int envlen = Rf_length(env);

    R_LockEnvironment(env, FALSE);
    int env_locked = R_EnvironmentIsLocked(env);

    const char *nms[] = {"types", "locked1", "locked2", "active1", "exists1", "exists2", "envlen", "env_locked", ""};
    SEXP out = PROTECT(mkNamed(VECSXP, nms));
    SET_VECTOR_ELT(out, 0, types);
    SET_VECTOR_ELT(out, 1, ScalarLogical(locked1));
    SET_VECTOR_ELT(out, 2, ScalarLogical(locked2));
    SET_VECTOR_ELT(out, 3, ScalarLogical(active1));
    SET_VECTOR_ELT(out, 4, ScalarLogical(exists1));
    SET_VECTOR_ELT(out, 5, ScalarLogical(exists2));
    SET_VECTOR_ELT(out, 6, ScalarInteger(envlen));
    SET_VECTOR_ELT(out, 7, ScalarLogical(env_locked));
    UNPROTECT(2);
    return out;
}

/* ---- Dots API ----------------------------------------------------------- */

SEXP rt_m5_dots(SEXP env)
{
    int ex = R_DotsExist(env);
    if (!ex)
        return ScalarLogical(FALSE);
    int len = R_DotsLength(env);
    SEXP nms = PROTECT(R_DotsNames(env));
    SEXP e1 = PROTECT(R_DotsElt(1, env));
    SEXP e2 = PROTECT(R_DotsElt(2, env));
    const char *onms[] = {"exist", "len", "names", "e1", "e2", ""};
    SEXP out = PROTECT(mkNamed(VECSXP, onms));
    SET_VECTOR_ELT(out, 0, ScalarLogical(ex));
    SET_VECTOR_ELT(out, 1, ScalarInteger(len));
    SET_VECTOR_ELT(out, 2, nms);
    SET_VECTOR_ELT(out, 3, e1);
    SET_VECTOR_ELT(out, 4, e2);
    UNPROTECT(4);
    return out;
}

/* ---- R 4.6 Attribute API ------------------------------------------------ */

static SEXP map_find_tag(SEXP tag, SEXP attr, void *data)
{
    const char *want = (const char *) data;
    if (!strcmp(CHAR(PRINTNAME(tag)), want))
        return attr;
    return NULL;
}

SEXP rt_m5_attrib(SEXP x)
{
    int cnt = (int) R_getAttribCount(x);
    SEXP nms = PROTECT(R_getAttribNames(x));
    int has_a = R_hasAttrib(x, install("a"));
    int has_z = R_hasAttrib(x, install("z"));
    SEXP found = R_mapAttrib(x, map_find_tag, (void *) "b");
    if (found == NULL) found = R_NilValue;
    PROTECT(found);

    SEXP dst = PROTECT(allocVector(INTSXP, 2));
    SET_INTEGER_ELT(dst, 0, 1);
    SET_INTEGER_ELT(dst, 1, 2);
    SHALLOW_DUPLICATE_ATTRIB(dst, x);
    int any1 = ANY_ATTRIB(dst);
    CLEAR_ATTRIB(dst);
    int any2 = ANY_ATTRIB(dst);

    const char *onms[] = {"count", "names", "has_a", "has_z", "found", "any1", "any2", ""};
    SEXP out = PROTECT(mkNamed(VECSXP, onms));
    SET_VECTOR_ELT(out, 0, ScalarInteger(cnt));
    SET_VECTOR_ELT(out, 1, nms);
    SET_VECTOR_ELT(out, 2, ScalarLogical(has_a));
    SET_VECTOR_ELT(out, 3, ScalarLogical(has_z));
    SET_VECTOR_ELT(out, 4, found);
    SET_VECTOR_ELT(out, 5, ScalarLogical(any1));
    SET_VECTOR_ELT(out, 6, ScalarLogical(any2));
    UNPROTECT(4);
    return out;
}

/* ---- Namespaces, closures, scalars, numerics ---------------------------- */

SEXP rt_m5_misc(void)
{
    SEXP ns_base = R_getRegisteredNamespace("base");
    SEXP ns_none = R_getRegisteredNamespace("no_such_pkg_xyz");
    int is_ns = R_IsNamespaceEnv(ns_base);

    SEXP fn = PROTECT(R_mkClosure(R_NilValue, ScalarInteger(123), R_GlobalEnv));
    SEXP call_fn = PROTECT(lang1(fn));
    SEXP fn_val = PROTECT(eval(call_fn, R_GlobalEnv));

    SEXP m = PROTECT(allocMatrix(INTSXP, 2, 3));
    for (int i = 0; i < 6; i++)
        SET_INTEGER_ELT(m, i, i + 1);

    Rcomplex z = {3.0, 4.0};
    SEXP sc = PROTECT(ScalarComplex(z));
    SEXP sr = PROTECT(ScalarRaw(0x2a));

    SEXP num = PROTECT(allocVector(REALSXP, 5));
    SET_REAL_ELT(num, 0, R_pow(2.0, 10.0));
    SET_REAL_ELT(num, 1, R_pow_di(3.0, 4));
    SET_REAL_ELT(num, 2, Rf_fmin2(5.0, 2.0));
    SET_REAL_ELT(num, 3, Rf_fmax2(5.0, 2.0));
    SET_REAL_ELT(num, 4, (double) Rf_imin2(9, 4));

    SEXP flags = PROTECT(allocVector(LGLSXP, 5));
    SET_LOGICAL_ELT(flags, 0, R_IsNA(NA_REAL));
    SET_LOGICAL_ELT(flags, 1, R_IsNaN(R_NaN));
    SET_LOGICAL_ELT(flags, 2, R_IsNA(R_NaN));
    SET_LOGICAL_ELT(flags, 3, R_finite(1.0));
    SET_LOGICAL_ELT(flags, 4, R_finite(R_PosInf));

    int ident = R_compute_identical(m, m, 16);

    const char *onms[] = {"is_ns", "ns_none_null", "fn_val", "mat", "sc", "sr", "num", "flags", "ident", ""};
    SEXP out = PROTECT(mkNamed(VECSXP, onms));
    SET_VECTOR_ELT(out, 0, ScalarLogical(is_ns));
    SET_VECTOR_ELT(out, 1, ScalarLogical(ns_none == R_NilValue));
    SET_VECTOR_ELT(out, 2, fn_val);
    SET_VECTOR_ELT(out, 3, m);
    SET_VECTOR_ELT(out, 4, sc);
    SET_VECTOR_ELT(out, 5, sr);
    SET_VECTOR_ELT(out, 6, num);
    SET_VECTOR_ELT(out, 7, flags);
    SET_VECTOR_ELT(out, 8, ScalarLogical(ident));
    UNPROTECT(9);
    return out;
}
