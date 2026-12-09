// A shared object whose initializer and finalizer set R_CStackLimit (the
// limits come from CSTACK_CTOR_LIMIT and CSTACK_DTOR_LIMIT, unset: no
// change): native code that runs in dyn.load's dlopen and dyn.unload's
// dlclose, not in a .Call (cases/cstack_sync.R, case (e)).
#include <stdint.h>
#include <stdlib.h>
#include <R.h>
#include <Rinternals.h>

extern uintptr_t R_CStackLimit;

static void set_from(const char *var) {
    const char *v = getenv(var);
    if (v && *v) R_CStackLimit = (uintptr_t) strtod(v, NULL);
}

__attribute__((constructor)) static void cstack_ctor(void) { set_from("CSTACK_CTOR_LIMIT"); }

__attribute__((destructor)) static void cstack_dtor(void) { set_from("CSTACK_DTOR_LIMIT"); }

// a routine, so that R CMD SHLIB's object is an ordinary package library
SEXP cstack_ctor_loaded(void) { return ScalarLogical(TRUE); }
