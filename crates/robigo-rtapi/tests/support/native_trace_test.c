/* A package's code that fails (tests/native_trace.rs): ROBIGO_NATIVE_TRACE's
 * frames must name these functions, and, built with native-trace-dwarf,
 * this file and the marked lines. Built with -g (common.rs, CC_ARGS). The
 * functions are global so that dladdr names them without DWARF. */
#include <signal.h>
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

static SEXP nt_up_body(void *data)
{
    (void) data;
    Rf_error("nt_up_body: failing under R_UnwindProtect"); /* NT_UP_BODY */
}

static void nt_up_clean(void *data, Rboolean jump)
{
    (void) data;
    (void) jump;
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
    if (code == 6) /* a bad object handed to a machine-entry API export: the fault is in robigo */
        (void) Rf_duplicate((SEXP) (intptr_t) 16); /* NT_BAD_SEXP */
    if (code == 7) { /* a call through a null function pointer */
        void (*volatile f)(void) = (void (*)(void)) (intptr_t) (code - 7);
        f(); /* NT_NULL_CALL */
    }
    if (code == 8) /* an error in a callback of the API */
        (void) R_UnwindProtect(nt_up_body, NULL, nt_up_clean, NULL, NULL); /* NT_UNWIND */
}

/* SIGPIPE's default disposition back, as a package (or GNU R's own
 * handler) can have it: robigo-rt, a Rust program, starts ignoring it */
SEXP nt_pipe_default(void)
{
    signal(SIGPIPE, SIG_DFL);
    return R_NilValue;
}

SEXP nt_call(SEXP code)
{
    nt_inner(Rf_asInteger(code));
    return Rf_ScalarInteger(0);
}
