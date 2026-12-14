/* A shared object whose C constructor calls allocating R C API functions
 * during `dlopen` (mirroring dplyr's C++ static initializers in src/init.cpp)
 * and whose C destructor releases the preserved object during `dlclose`. */
#include <R.h>
#include <Rinternals.h>
#include <R_ext/Rdynload.h>

static SEXP saved_sym = NULL;
static SEXP saved_vec = NULL;

__attribute__((constructor)) static void dlctor_init(void)
{
    saved_sym = Rf_install("dlctor_static_sym");
    SEXP klasses = Rf_allocVector(STRSXP, 3);
    R_PreserveObject(klasses);
    SET_STRING_ELT(klasses, 0, Rf_mkChar("vctrs_list_of"));
    SET_STRING_ELT(klasses, 1, Rf_mkChar("vctrs_vctr"));
    SET_STRING_ELT(klasses, 2, Rf_mkChar("list"));
    saved_vec = klasses;
}

__attribute__((destructor)) static void dlctor_fini(void)
{
    if (saved_vec != NULL) {
        R_ReleaseObject(saved_vec);
        saved_vec = NULL;
    }
}

SEXP dlctor_vec(void)
{
    return saved_vec;
}

SEXP dlctor_sym_name(void)
{
    return Rf_ScalarString(PRINTNAME(saved_sym));
}

static const R_CallMethodDef CallEntries[] = {
    {"dlctor_vec", (DL_FUNC)&dlctor_vec, 0},
    {"dlctor_sym_name", (DL_FUNC)&dlctor_sym_name, 0},
    {NULL, NULL, 0}
};

void R_init_dl_ctor(DllInfo *dll)
{
    R_registerRoutines(dll, NULL, CallEntries, NULL, NULL);
    R_useDynamicSymbols(dll, FALSE);
}
