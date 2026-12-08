/* A package's code that fails (tests/native_trace.rs): ROBIGO_NATIVE_TRACE's
 * frames must name these functions, and, built with native-trace-dwarf,
 * this file and the marked lines. Built with -g (common.rs, CC_ARGS). The
 * functions are global so that dladdr names them without DWARF. */
#include <stdint.h>
#include <stdlib.h>
#include <Rinternals.h>

/* unbounded recursion: a C stack overflow, which faults on the guard page */
__attribute__((noinline)) int nt_deep(int n)
{
    volatile char pad[256];
    pad[0] = (char) n;
    return nt_deep(n + 1) + pad[0];
}

__attribute__((noinline)) void nt_inner(int code)
{
    if (code == 1)
        Rf_error("nt_inner: failing on purpose"); /* NT_ERROR */
    if (code == 2) {
        /* a null pointer the compiler cannot see is one */
        volatile int *p = (volatile int *) (intptr_t) (code - 2);
        *p = 42; /* NT_SEGV */
    }
    if (code == 3)
        abort(); /* NT_ABORT */
    if (code == 4)
        (void) INTEGER(R_NilValue); /* NT_ACCESSOR */
    if (code == 5)
        (void) nt_deep(0);
}

SEXP nt_call(SEXP code)
{
    nt_inner(Rf_asInteger(code));
    return Rf_ScalarInteger(0);
}
