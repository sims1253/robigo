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

/* Process-wide fallback block for threads with no attached isolate (e.g.
 * OpenMP worker threads, #1306). Its `isolate`, `R_PPStack*`, `R_VStack`,
 * `gc_move`, and `R_ParseError*` fields remain permanently zero/NULL so no
 * foreign thread can ever enter an isolate, touch a protect stack, allocate,
 * or race on GC flags. Its 46 process-wide immortal constants (`R_NilValue`,
 * `R_UnboundValue`, `R_MissingArg`, `R_NaString`, `R_BlankString`, and the
 * 41 `ROBIGO_CAPI_SYMBOLS`) are populated once on first isolate creation and
 * never cleared; its 6 per-isolate SEXPs (`R_GlobalEnv`, `R_EmptyEnv`,
 * `R_BaseEnv`, `R_BaseNamespace`, `R_BlankScalarString`,
 * `R_NamespaceRegistry`) and locale words follow the single fallback-owner
 * isolate and are cleared to NULL/0 when that isolate drops. */
static struct robigo_cglobals robigo_cg_fallback;

/* Atomic release stores publish pointers/locale ints without tearing. The
 * happens-before edge for OpenMP worker threads (including pre-spawned thread
 * pools) is established by the OpenMP fork barrier / thread creation after
 * `OwnedIsolate` initialization (`register_fallback`) has completed on the
 * owning thread. */
#if defined(_MSC_VER) && !defined(__clang__)
#include <intrin.h>
static inline void rb_store_sexp(SEXP *dst, SEXP v)
{
    _InterlockedExchangePointer((void *volatile *) dst, (void *) v);
}
static inline void rb_store_int(int *dst, int v)
{
    _InterlockedExchange((long volatile *) dst, (long) v);
}
#else
static inline void rb_store_sexp(SEXP *dst, SEXP v)
{
    __atomic_store_n(dst, v, __ATOMIC_RELEASE);
}
static inline void rb_store_int(int *dst, int v)
{
    __atomic_store_n(dst, v, __ATOMIC_RELEASE);
}
#endif

/* L6: the isolate thread-local. Exported from the executable (robigo-rt
 * links with -rdynamic) on Unix, initialized to `&robigo_cg_fallback` so
 * every new thread (including OpenMP workers) starts with readable C API
 * constants instead of NULL. On Windows PE/COFF, packages reach TLS via
 * `robigo_rtcore_cg()`, which maps NULL to `&robigo_cg_fallback` without
 * requiring a PE `.tls` relocation. */
#ifdef _WIN32
static ROBIGO_TLS struct robigo_cglobals *robigo_cg;
#else
ROBIGO_TLS struct robigo_cglobals *robigo_cg = &robigo_cg_fallback;
#endif

/* Rust (and Windows packages via robigo_capi.h) reaches the thread-local
 * through these accessors. `robigo_rtcore_cg` never returns NULL. */
struct robigo_cglobals *robigo_rtcore_cg(void)
{
    struct robigo_cglobals *g = robigo_cg;
    return g ? g : &robigo_cg_fallback;
}

/* Internal Rust fast path for `capi::current()`: returns NULL when this thread
 * has no attached isolate (either NULL TLS on Windows or `&robigo_cg_fallback`)
 * in a single C call. */
struct robigo_cglobals *robigo_rtcore_attached_cg(void)
{
    struct robigo_cglobals *g = robigo_cg;
    return g == &robigo_cg_fallback ? NULL : g;
}

void robigo_rtcore_set_cg(struct robigo_cglobals *g)
{
    robigo_cg = g ? g : &robigo_cg_fallback;
}

struct robigo_cglobals *robigo_rtcore_fallback_cg(void)
{
    return &robigo_cg_fallback;
}

void robigo_rtcore_fallback_set_shared(const struct robigo_cglobals *src)
{
    rb_store_sexp(&robigo_cg_fallback.R_NilValue, src->R_NilValue);
    rb_store_sexp(&robigo_cg_fallback.R_UnboundValue, src->R_UnboundValue);
    rb_store_sexp(&robigo_cg_fallback.R_MissingArg, src->R_MissingArg);
    rb_store_sexp(&robigo_cg_fallback.R_NaString, src->R_NaString);
    rb_store_sexp(&robigo_cg_fallback.R_BlankString, src->R_BlankString);
#define RB_STORE_SYM(name, str) rb_store_sexp(&robigo_cg_fallback.name, src->name);
    ROBIGO_CAPI_SYMBOLS(RB_STORE_SYM)
#undef RB_STORE_SYM
}

void robigo_rtcore_fallback_set_owner(const struct robigo_cglobals *src)
{
    rb_store_sexp(&robigo_cg_fallback.R_GlobalEnv, src->R_GlobalEnv);
    rb_store_sexp(&robigo_cg_fallback.R_EmptyEnv, src->R_EmptyEnv);
    rb_store_sexp(&robigo_cg_fallback.R_BaseEnv, src->R_BaseEnv);
    rb_store_sexp(&robigo_cg_fallback.R_BaseNamespace, src->R_BaseNamespace);
    rb_store_sexp(&robigo_cg_fallback.R_BlankScalarString, src->R_BlankScalarString);
    rb_store_sexp(&robigo_cg_fallback.R_NamespaceRegistry, src->R_NamespaceRegistry);
    rb_store_int(&robigo_cg_fallback.mbcslocale, src->mbcslocale);
    rb_store_int(&robigo_cg_fallback.R_MB_CUR_MAX, src->R_MB_CUR_MAX);
}

void robigo_rtcore_fallback_clear_owner(void)
{
    rb_store_sexp(&robigo_cg_fallback.R_GlobalEnv, NULL);
    rb_store_sexp(&robigo_cg_fallback.R_EmptyEnv, NULL);
    rb_store_sexp(&robigo_cg_fallback.R_BaseEnv, NULL);
    rb_store_sexp(&robigo_cg_fallback.R_BaseNamespace, NULL);
    rb_store_sexp(&robigo_cg_fallback.R_BlankScalarString, NULL);
    rb_store_sexp(&robigo_cg_fallback.R_NamespaceRegistry, NULL);
    rb_store_int(&robigo_cg_fallback.mbcslocale, 0);
    rb_store_int(&robigo_cg_fallback.R_MB_CUR_MAX, 0);
}

void robigo_rtcore_fallback_set_locale(int mbcs, int max)
{
    rb_store_int(&robigo_cg_fallback.mbcslocale, mbcs);
    rb_store_int(&robigo_cg_fallback.R_MB_CUR_MAX, max);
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
