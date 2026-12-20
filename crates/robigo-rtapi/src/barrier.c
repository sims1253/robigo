/* The calls api.c makes straight into package code, each from a frame of
 * its own here, built without unwind tables (build.rs). api.c has unwind
 * tables, so that ROBIGO_NATIVE_TRACE walks out of its frames into the
 * package code that called the API (src/native_trace); a C++ exception
 * thrown by the package code called here must still not cross api.c's
 * frames into the package's caller, past robigo's state (R_UnwindProtect's
 * continuation, R_withCallingErrorHandler's handler stack, R_mapAttrib's
 * protections). These are all of api.c's indirect calls: `objdump -d` of
 * its object shows no `call *` outside this file. libgcc's search
 * stops at a frame without tables, so it ends in std::terminate here, as
 * it ended at api.c's own frames before they had tables.
 *
 * The empty asm after each call keeps it from being a tail call (a jump
 * would leave no frame of this file on the stack), and `noinline` keeps
 * it out of api.c's frames under a link-time optimization. The types are GNU R's
 * (SEXP a pointer, Rboolean an int-sized enum), which api.c passes.
 *
 * Hidden: robigo's executable exports every C symbol to packages, and
 * these are not part of the API (nor of package-suite.py's library key,
 * which hashes the exported names). */

typedef struct SEXPREC *SEXP;

#ifdef _WIN32
#define BARRIER __attribute__((noinline))
#else
#define BARRIER __attribute__((visibility("hidden"), noinline))
#endif

BARRIER SEXP robigo_rtapi_barrier_body(SEXP (*f)(void *), void *data)
{
    SEXP r = f(data);
    __asm__ volatile("" : "+r"(r) : : "memory");
    return r;
}

BARRIER void robigo_rtapi_barrier_cleanup(void (*f)(void *, int), void *data, int jump)
{
    f(data, jump);
    __asm__ volatile("" : : : "memory");
}

BARRIER SEXP robigo_rtapi_barrier_map(SEXP (*f)(SEXP, SEXP, void *), SEXP tag, SEXP attr, void *data)
{
    SEXP r = f(tag, attr, data);
    __asm__ volatile("" : "+r"(r) : : "memory");
    return r;
}
