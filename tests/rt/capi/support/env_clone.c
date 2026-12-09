/* rlang's env_clone() (rlang 1.3.0, src/rlang/env.c: r_env_clone and
 * r_env_coalesce, built against R >= 4.6.0): a new hashed environment from
 * R_NewEnv, then every binding of the source copied by its type through
 * R_GetBindingType and the binding constructors of the C API. testthat
 * runs a package's tests in such a clone of its namespace (#189). */
#include <R.h>
#include <Rinternals.h>

SEXP rt_env_clone(SEXP env, SEXP parent)
{
    if (parent == R_NilValue)
        parent = R_ParentEnv(env);
    int size = Rf_length(env);
    if (size < 29)
        size = 29;
    SEXP out = PROTECT(R_NewEnv(parent, TRUE, size));
    SEXP syms = PROTECT(R_envSymbols(env));
    R_xlen_t n = XLENGTH(syms);
    for (R_xlen_t i = 0; i < n; i++) {
        SEXP sym = VECTOR_ELT(syms, i);
        if (R_existsVarInFrame(out, sym))
            continue;
        switch (R_GetBindingType(sym, env)) {
        case R_BindingTypeUnbound:
            break;
        case R_BindingTypeValue:
            Rf_defineVar(sym, R_getVar(sym, env, FALSE), out);
            break;
        case R_BindingTypeDelayed:
            R_MakeDelayedBinding(sym, R_DelayedBindingExpression(sym, env),
                                 R_DelayedBindingEnvironment(sym, env), out);
            break;
        case R_BindingTypeForced:
            R_MakeForcedBinding(sym, R_ForcedBindingExpression(sym, env),
                                R_getVar(sym, env, FALSE), out);
            break;
        case R_BindingTypeMissing:
            R_MakeMissingBinding(sym, out);
            break;
        case R_BindingTypeActive:
            R_MakeActiveBinding(sym, R_ActiveBindingFunction(sym, env), out);
            break;
        default:
            error("rt_env_clone: unknown binding type %d",
                  (int) R_GetBindingType(sym, env));
        }
    }
    UNPROTECT(2);
    return out;
}

/* R_GetBindingType's answer, by name */
SEXP rt_binding_type(SEXP sym, SEXP env)
{
    R_BindingType_t type = R_GetBindingType(sym, env);
    switch (type) {
    case R_BindingTypeUnbound: return mkString("unbound");
    case R_BindingTypeValue:   return mkString("value");
    case R_BindingTypeMissing: return mkString("missing");
    case R_BindingTypeDelayed: return mkString("delayed");
    case R_BindingTypeForced:  return mkString("forced");
    case R_BindingTypeActive:  return mkString("active");
    default:
        error("rt_binding_type: unknown binding type %d", (int) type);
    }
}
