/* robigo's per-isolate C globals (docs/g3.md §11, L6): what GNU R keeps in
 * process globals that C code reads (R_NilValue, R_GlobalEnv, the symbol
 * shortcuts, R_PPStack and R_PPStackTop, R_VStack), one block per isolate,
 * reached through the one thread-local the C API has, robigo_cg: the block
 * of the isolate whose native code runs on this thread, else of the
 * isolate made on this thread (a signal handler finds it). robigo's
 * Rinternals.h (robigo-rtapi's include/) makes GNU R's names macros over
 * it, after GNU R 4.6.2's own declarations.
 *
 * The runtime (robigo-rtcore, capi.rs) declares the same layout as a
 * #[repr(C)] struct, checked against this one (capi.c's layout table) when
 * an isolate is made and in the crate's tests. */
#ifndef ROBIGO_CAPI_H_
#define ROBIGO_CAPI_H_

/* (Rinternals.h's, repeated: identical typedefs may repeat in C11) */
typedef struct SEXPREC *SEXP;

/* The symbol shortcuts of Rinternals.h, in its order: R_<name>, the
 * symbol's name. */
#define ROBIGO_CAPI_SYMBOLS(X) \
    X(R_AsCharacterSymbol, "as.character") \
    X(R_AtsignSymbol, "@") \
    X(R_baseSymbol, "base") \
    X(R_BaseSymbol, "base") \
    X(R_BraceSymbol, "{") \
    X(R_Bracket2Symbol, "[[") \
    X(R_BracketSymbol, "[") \
    X(R_ClassSymbol, "class") \
    X(R_DeviceSymbol, ".Device") \
    X(R_DimNamesSymbol, "dimnames") \
    X(R_DimSymbol, "dim") \
    X(R_DollarSymbol, "$") \
    X(R_DotsSymbol, "...") \
    X(R_DoubleColonSymbol, "::") \
    X(R_DropSymbol, "drop") \
    X(R_EvalSymbol, "eval") \
    X(R_FunctionSymbol, "function") \
    X(R_LastvalueSymbol, ".Last.value") \
    X(R_LevelsSymbol, "levels") \
    X(R_ModeSymbol, "mode") \
    X(R_NaRmSymbol, "na.rm") \
    X(R_NameSymbol, "name") \
    X(R_NamesSymbol, "names") \
    X(R_NamespaceEnvSymbol, ".__NAMESPACE__.") \
    X(R_PackageSymbol, "package") \
    X(R_PreviousSymbol, "previous") \
    X(R_QuoteSymbol, "quote") \
    X(R_RowNamesSymbol, "row.names") \
    X(R_SeedsSymbol, ".Random.seed") \
    X(R_SortListSymbol, "sort.list") \
    X(R_SourceSymbol, "source") \
    X(R_SpecSymbol, "spec") \
    X(R_TripleColonSymbol, ":::") \
    X(R_TspSymbol, "tsp") \
    X(R_dot_defined, ".defined") \
    X(R_dot_Method, ".Method") \
    X(R_dot_packageName, ".packageName") \
    X(R_dot_target, ".target") \
    X(R_dot_Generic, ".Generic") \
    /* and Defn.h's that GNU R's base-package natives use */ \
    X(R_SrcfileSymbol, "srcfile") \
    X(R_SrcrefSymbol, "srcref")

#define ROBIGO_CAPI_FIELD(name, str) SEXP name;

struct robigo_cglobals {
    /* the constants and fixed environments (the objects never move: they
     * are marked as seen by C when the isolate is made) */
    SEXP R_NilValue;
    SEXP R_GlobalEnv;
    SEXP R_EmptyEnv;
    SEXP R_BaseEnv;
    SEXP R_BaseNamespace;
    SEXP R_UnboundValue;
    SEXP R_MissingArg;
    SEXP R_NaString;
    SEXP R_BlankString;
    SEXP R_BlankScalarString;
    ROBIGO_CAPI_SYMBOLS(ROBIGO_CAPI_FIELD)
    /* the protect stack: R_PPStack[0 .. R_PPStackTop) are roots */
    SEXP *R_PPStack;
    int R_PPStackTop;
    int R_PPStackSize;
    /* R_alloc's stack (memory.c's R_VStack): the newest block, linked
     * through ATTRIB; vmaxget() is this word */
    SEXP R_VStack;
    /* ROBIGO_GC_MOVE is on: every object C is handed is marked as seen by
     * C, so the debug collector leaves it in place */
    int gc_move;
    /* GNU R's parser globals (Defn.h, GNU R's types and sizes:
     * PARSE_ERROR_SIZE and PARSE_CONTEXT_SIZE are 256), which a native's
     * parser (tools' gramRd.c, gramLatex.c) writes and parseError reads */
    int R_ParseError;
    int R_ParseContextLast;
    int R_ParseContextLine;
    char R_ParseErrorMsg[256];
    char R_ParseContext[256];
    /* the locale's (Defn.h's mbcslocale and R_MB_CUR_MAX), set from the
     * isolate's LC_CTYPE when it is made and when Sys.setlocale changes it */
    int mbcslocale;
    int R_MB_CUR_MAX;
    /* the isolate (opaque to C) */
    void *isolate;
    /* Rinternals.h's legacy non-API R_NamespaceRegistry: last, so a library
     * built against an older block reads every other field where it was */
    SEXP R_NamespaceRegistry;
};

#undef ROBIGO_CAPI_FIELD

/* ROBIGO_TLS: thread-local storage, initial-exec on ELF where the compiler
 * can say so (GCC and Clang, in C and C++): the executable's static TLS
 * block, which a dlopen'ed package reaches with one load. On Apple/Mach-O,
 * Darwin uses Mach-O TLV descriptors (`__thread` without `initial-exec`).
 *
 * On Windows PE/COFF (`_WIN32`), thread-local variables cannot be imported
 * directly across a DLL boundary: external headers and packages reach the
 * current isolate's block through the exported C accessor `robigo_rtcore_cg()`
 * instead (`#define robigo_cg (robigo_rtcore_cg())`). Inside `capi.c`
 * (`ROBIGO_INTERNAL_CG`), `robigo_cg` remains the direct TLS variable. */
#if defined(_WIN32)
#if defined(__GNUC__) || defined(__clang__)
#define ROBIGO_TLS __thread
#elif defined(_MSC_VER)
#define ROBIGO_TLS __declspec(thread)
#elif defined(__cplusplus) && __cplusplus >= 201103L
#define ROBIGO_TLS thread_local
#elif defined(__STDC_VERSION__) && __STDC_VERSION__ >= 201112L
#define ROBIGO_TLS _Thread_local
#else
#error "robigo_capi.h: robigo_cg needs thread-local storage"
#endif

#ifdef __cplusplus
extern "C" {
#endif
extern struct robigo_cglobals *robigo_rtcore_cg(void);
/* Thin CLI launcher entry point in R.dll / libR (#1269). */
extern void robigo_cli_main(void);
#ifdef __cplusplus
}
#endif

#ifndef ROBIGO_INTERNAL_CG
#define robigo_cg (robigo_rtcore_cg())
#endif
#else
#if defined(__APPLE__) && (defined(__GNUC__) || defined(__clang__))
#define ROBIGO_TLS __thread
#elif defined(__GNUC__) || defined(__clang__)
#define ROBIGO_TLS __thread __attribute__((tls_model("initial-exec")))
#elif defined(__cplusplus) && __cplusplus >= 201103L
#define ROBIGO_TLS thread_local
#elif defined(__STDC_VERSION__) && __STDC_VERSION__ >= 201112L
#define ROBIGO_TLS _Thread_local
#else
#error "robigo_capi.h: robigo_cg needs thread-local storage (C11 _Thread_local, C++11 thread_local or GNU __thread)"
#endif

/* L6: the isolate thread-local. The block of the isolate whose native code
 * runs on this thread; set by every native entry and restored when it
 * returns or is left. Defined in robigo-rtcore's capi.c.
 *
 * Off an isolate's thread (e.g. an OpenMP worker thread or before any
 * isolate starts on this thread), `robigo_cg` points to a process-wide
 * static fallback block (`isolate == NULL`, `R_PPStack == NULL`,
 * `gc_move == 0`) rather than NULL, so the 46 process-wide immortal C API
 * constants (`R_NilValue`, `R_NaString`, `R_BlankString`, `R_UnboundValue`,
 * `R_MissingArg`, and all 41 `R_*Symbol`s) are readable from foreign threads
 * without faulting once the first isolate has initialized (#1306). The
 * fallback-owner isolate's 6 per-isolate objects (`R_GlobalEnv`,
 * `R_EmptyEnv`, `R_BaseEnv`, `R_BaseNamespace`, `R_BlankScalarString`,
 * `R_NamespaceRegistry`) and locale words (`mbcslocale`, `R_MB_CUR_MAX`) are
 * populated while an owner isolate is live and cleared to NULL/0 before the
 * first isolate starts and when the owner drops (poisoned owners included),
 * while isolate-requiring entries always see `isolate == NULL` and refuse
 * foreign-thread entry cleanly. */
extern ROBIGO_TLS struct robigo_cglobals *robigo_cg;
#endif

#endif /* ROBIGO_CAPI_H_ */
