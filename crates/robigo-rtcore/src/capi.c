/* The C side of robigo-rtcore's C API state (capi.rs): the one
 * thread-local of the C API (docs/g3.md §11, L6) and the layout of the
 * per-isolate C globals as C sees it (include/robigo_capi.h), for the
 * runtime to check its #[repr(C)] declaration against. */
#include <stddef.h>
#include <stdalign.h>
#ifdef __APPLE__
#include <stdlib.h>
#include <xlocale.h>
#endif
#define ROBIGO_INTERNAL_CG 1
#include <robigo_capi.h>

#ifdef __APPLE__
/* Expose Darwin's MB_CUR_MAX_L(loc) macro (whose underlying libc symbol name
 * varies with Mach-O underscore prefixing) to Rust without hardcoding the
 * private symbol name. */
int robigo_rtcore_mb_cur_max_l(locale_t loc)
{
    return MB_CUR_MAX_L(loc);
}
#endif

/* L6: the isolate thread-local. Exported from the executable (robigo-rt
 * links with -rdynamic) on Unix; on Windows, exported via `robigo_rtcore_cg`. */
#ifdef _WIN32
static ROBIGO_TLS struct robigo_cglobals *robigo_cg;
#else
ROBIGO_TLS struct robigo_cglobals *robigo_cg;
#endif

/* Rust reaches the thread-local through these two (Rust has no C
 * thread-locals). */
struct robigo_cglobals *robigo_rtcore_cg(void)
{
    return robigo_cg;
}

void robigo_rtcore_set_cg(struct robigo_cglobals *g)
{
    robigo_cg = g;
}

/* The block of the isolate made on this thread, while it lives (capi.rs
 * adopt_home): what robigo_cg names between native calls. Not exported. */
static ROBIGO_TLS struct robigo_cglobals *robigo_home;

struct robigo_cglobals *robigo_rtcore_home(void)
{
    return robigo_home;
}

void robigo_rtcore_set_home(struct robigo_cglobals *g)
{
    robigo_home = g;
}

#define F(f) offsetof(struct robigo_cglobals, f),
#define SYMF(name, str) offsetof(struct robigo_cglobals, name),

/* sizeof, alignof, then the offset of every field in declaration order;
 * capi.rs lists the same fields in the same order. */
_Static_assert(sizeof(((struct robigo_cglobals *) 0)->R_ParseErrorMsg) == 256, "PARSE_ERROR_SIZE");
_Static_assert(sizeof(((struct robigo_cglobals *) 0)->R_ParseContext) == 256, "PARSE_CONTEXT_SIZE");
const size_t robigo_cglobals_layout[] = {
    sizeof(struct robigo_cglobals),
    alignof(struct robigo_cglobals),
    F(R_NilValue)
    F(R_GlobalEnv)
    F(R_EmptyEnv)
    F(R_BaseEnv)
    F(R_BaseNamespace)
    F(R_UnboundValue)
    F(R_MissingArg)
    F(R_NaString)
    F(R_BlankString)
    F(R_BlankScalarString)
    ROBIGO_CAPI_SYMBOLS(SYMF)
    F(R_PPStack)
    F(R_PPStackTop)
    F(R_PPStackSize)
    F(R_VStack)
    F(gc_move)
    F(R_ParseError)
    F(R_ParseContextLast)
    F(R_ParseContextLine)
    F(R_ParseErrorMsg)
    F(R_ParseContext)
    F(mbcslocale)
    F(R_MB_CUR_MAX)
    F(isolate)
    F(R_NamespaceRegistry)
};

const size_t robigo_cglobals_layout_len = sizeof robigo_cglobals_layout / sizeof robigo_cglobals_layout[0];

/* The symbols' names, in the struct's order, for the runtime to intern. */
#define SYMNAME(name, str) str,
const char *const robigo_cglobals_symbols[] = { ROBIGO_CAPI_SYMBOLS(SYMNAME) };
const size_t robigo_cglobals_nsymbols = sizeof robigo_cglobals_symbols / sizeof robigo_cglobals_symbols[0];
