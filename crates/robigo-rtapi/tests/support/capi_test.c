/* Package code for robigo-rtapi's tests (tests/capi.rs), built against GNU R
 * 4.6.2's headers with robigo's Rinternals.h in front, as packages are, and
 * called through .Call. Each routine says which test uses it. State lives
 * in thread-locals: each test runs its own isolate on its own thread. */
#define _GNU_SOURCE /* RTLD_DEFAULT */
#include <dlfcn.h>
#define ENABLE_LEGACY_NONAPI_FUNS
#include <R.h>
#include <Rinternals.h>
#include <R_ext/Altrep.h>
#include <R_ext/GraphicsEngine.h>
#define HAVE_SYS_SELECT_H
#define USE_BASE_R_SUPPORT
#include <R_ext/eventloop.h>
#include <setjmp.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

/* a log the tests read back (rt_log_take) */
static __thread char logbuf[4096];

static void logmsg(const char *m)
{
    size_t len = strlen(logbuf);
    if (len + 2 > sizeof logbuf)
        return; /* full: the message and its ';' do not fit */
    strncat(logbuf, m, sizeof logbuf - len - 2);
    strcat(logbuf, ";");
}

SEXP rt_log_take(void)
{
    SEXP s = mkString(logbuf);
    logbuf[0] = '\0';
    return s;
}

/* a libR entry called by name, as a package calls one robigo has only a
 * stub of (the libr_stubs tests) */
SEXP rt_call_entry(SEXP name)
{
    void (*f)(void) = (void (*)(void)) dlsym(RTLD_DEFAULT, CHAR(STRING_ELT(name, 0)));
    if (!f)
        error("no symbol %s", CHAR(STRING_ELT(name, 0)));
    f();
    return R_NilValue;
}

/* ---- the no-op .Call (its cost per crossing: the ledger) ------------- */

SEXP rt_noop3(SEXP a, SEXP b, SEXP c)
{
    (void) a; (void) b; (void) c;
    return R_NilValue;
}

/* ---- E8 1: an on.exit that catches its own error during an unwind ---- */

/* an error raised from C (R's stop() is the condition system's) */
SEXP rt_error(SEXP msg)
{
    error("%s", CHAR(STRING_ELT(msg, 0)));
    return R_NilValue;
}

/* .Call("rt_error", "inner") evaluated from here: R code between */
static void eval_stop_inner(void *data)
{
    (void) data;
    SEXP call = PROTECT(lang3(install(".Call"), mkString("rt_error"), mkString("inner")));
    eval(call, R_GlobalEnv);
    UNPROTECT(1);
}

/* on.exit code: catches the error it raises itself (R_ToplevelExec) */
SEXP rt_catch_inner(void)
{
    Rboolean ok = R_ToplevelExec(eval_stop_inner, NULL);
    logmsg(ok ? "inner returned" : "inner caught");
    return R_NilValue;
}

/* f() evaluated from C: the frame of this routine is between the error and
 * the catcher */
SEXP rt_eval_call(SEXP f)
{
    SEXP call = PROTECT(lang1(f));
    SEXP v = eval(call, R_GlobalEnv);
    UNPROTECT(1);
    logmsg("rt_eval_call returned");
    return v;
}

/* ---- E8 2: an R_UnwindProtect cleanup that catches resumes the
 * original continuation ------------------------------------------------ */

static SEXP body_original(void *data)
{
    (void) data;
    error("original");
    return R_NilValue;
}

static void raise_cleanups(void *data)
{
    (void) data;
    error("the cleanup's own");
}

static void cleanup_catches(void *data, Rboolean jump)
{
    (void) data;
    Rboolean ok = R_ToplevelExec(raise_cleanups, NULL);
    logmsg(jump ? "cleanup: jump" : "cleanup: no jump");
    logmsg(ok ? "cleanup: returned" : "cleanup: caught its own");
}

SEXP rt_unwind_catching_cleanup(void)
{
    SEXP cont = PROTECT(R_MakeUnwindCont());
    R_UnwindProtect(body_original, NULL, cleanup_catches, NULL, cont);
    UNPROTECT(1);
    logmsg("after R_UnwindProtect");
    return R_NilValue;
}

/* ---- E8 3: a C context's cend runs before the jump -------------------- */

typedef struct {
    volatile int *magic;
} cend_data;

static SEXP ewc_fails(void *data)
{
    (void) data;
    SEXP call = PROTECT(lang3(install(".Call"), mkString("rt_error"), mkString("from the body")));
    eval(call, R_GlobalEnv);
    UNPROTECT(1);
    return R_NilValue;
}

static void ewc_cleanup(void *data)
{
    cend_data *d = data;
    /* the routine's frame (and so the record's) is still there */
    logmsg(*d->magic == 0x5eed ? "cleanup: before the jump" : "cleanup: after the jump");
}

SEXP rt_exec_with_cleanup_fails(void)
{
    volatile int magic = 0x5eed;
    cend_data d = { &magic };
    R_ExecWithCleanup(ewc_fails, NULL, ewc_cleanup, &d);
    magic = 0;
    logmsg("R_ExecWithCleanup returned");
    return R_NilValue;
}

/* ---- nested native re-entry ---------------------------------------- */

/* f(n - 1) through eval while this frame holds a fresh vector only in C
 * locals and the protect stack; a collection in each level */
SEXP rt_nested(SEXP f, SEXP n)
{
    int k = asInteger(n);
    SEXP mine = PROTECT(allocVector(INTSXP, 64));
    for (int i = 0; i < 64; i++)
        INTEGER(mine)[i] = k * 1000 + i;
    SEXP inner = R_NilValue;
    if (k > 0) {
        SEXP call = PROTECT(lang2(f, ScalarInteger(k - 1)));
        inner = eval(call, R_GlobalEnv);
        UNPROTECT(1);
    }
    PROTECT(inner);
    R_gc();
    int sum = 0;
    for (int i = 0; i < 64; i++)
        sum += INTEGER(mine)[i] - k * 1000;
    SEXP ans = ScalarInteger(sum + (k > 0 ? asInteger(inner) : 0));
    UNPROTECT(2);
    return ans;
}

/* ---- cpp11's unwind protection: the cleanup leaves by longjmp ---------- */

static SEXP cpp11_body(void *data)
{
    SEXP call = PROTECT(lang3(install(".Call"), mkString("rt_error"), mkString((const char *) data)));
    eval(call, R_GlobalEnv);
    UNPROTECT(1);
    return R_NilValue;
}

static void cpp11_cleanup(void *jmpbuf, Rboolean jump)
{
    if (jump == TRUE)
        longjmp(*(jmp_buf *) jmpbuf, 1);
}

/* cpp11's unwind_protect (cpp11/protect.hpp) without C++: the cleanup
 * longjmps out of R_UnwindProtect back here, past its frame, and the code
 * here (cpp11's catch of unwind_exception at END_CPP11) resumes the unwind
 * with R_ContinueUnwind */
/* cpp11's continuation: one per session (cpp11 keeps it in a static and
 * preserves it); the tests keep it in an R variable */
SEXP rt_make_token(void)
{
    return R_MakeUnwindCont();
}

SEXP rt_cpp11(SEXP token, SEXP msg)
{
    int top_before = robigo_cg->R_PPStackTop;
    jmp_buf jmpbuf;
    if (setjmp(jmpbuf)) {
        /* (cpp11 throws, and its .Call wrapper catches) */
        logmsg(robigo_cg->R_PPStackTop == top_before ? "longjmp landed, stack as before" : "longjmp landed, stack moved");
        R_ContinueUnwind(token);
    }
    SEXP res = R_UnwindProtect(cpp11_body, (void *) CHAR(STRING_ELT(msg, 0)), cpp11_cleanup, &jmpbuf, token);
    return res;
}

/* a collection after the routine above: every segment the scan reads must
 * be live */
SEXP rt_collect(void)
{
    R_gc();
    return ScalarInteger(1);
}

/* ---- an R_alloc block, and L8: allocation parity ----------------------- */

/* an R_alloc block whose address C keeps only in a static across a full
 * collection: still where C's pointer points (no C stack word pins it, so
 * the moving debug collector must know the block is C's) */
static char *volatile r_alloc_saved;

static void __attribute__((noinline)) r_alloc_fill(void)
{
    r_alloc_saved = R_alloc(16, 1);
    snprintf(r_alloc_saved, 16, "kept");
}

SEXP rt_r_alloc_survives(void)
{
    r_alloc_fill();
    R_gc();
    SEXP top = (SEXP) vmaxget();
    return ScalarLogical((char *) RAW(top) == r_alloc_saved && strcmp(r_alloc_saved, "kept") == 0);
}

/* L8's probe, experiment A's method: an external pointer held only by this
 * C local, with a collection due (its registration allocated last), then
 * one call; TRUE if that call collected (the pointer is then finalized).
 * GNU R allocates on none of the paths `what` names but "new name", "cons"
 * and "tryEval constant" (protectedEval's R_PreserveObject of the value). */
static __thread int probe_done[1024];
static __thread int probe_k;

/* (each pointer's own flag: an earlier probe's pointer, finalized later,
 * must not count for this one) */
static void probe_fin(SEXP p)
{
    int *d = R_ExternalPtrAddr(p);
    if (d)
        *d = 1;
}

extern SEXP R_data_class(SEXP, Rboolean);
extern SEXP Rf_type2rstr(SEXPTYPE);

static void dummy_callable(void) {}

SEXP rt_register_dummy_callable(void)
{
    R_RegisterCCallable("m5probe", "dummy", (DL_FUNC) dummy_callable);
    return R_NilValue;
}

SEXP rt_collects_in(SEXP what, SEXP x)
{
    const char *w = CHAR(STRING_ELT(what, 0));
    int *done = &probe_done[probe_k++ % 1024];
    *done = 0;
    SEXP p = R_MakeExternalPtr(done, R_NilValue, R_NilValue);
    R_RegisterCFinalizer(p, probe_fin);
    /* p is held by this local only, and a collection is due */
    if (!strcmp(w, "install known")) install("names");
    else if (!strcmp(w, "new name")) install(CHAR(STRING_ELT(x, 0)));
    else if (!strcmp(w, "mkCharLenCE cached")) Rf_mkCharLenCE("names", 5, CE_UTF8);
    else if (!strcmp(w, "mkChar cached")) mkChar("names");
    else if (!strcmp(w, "ScalarLogical")) ScalarLogical(1);
    else if (!strcmp(w, "setAttrib existing")) setAttrib(x, R_NamesSymbol, getAttrib(x, R_NamesSymbol));
    else if (!strcmp(w, "getAttrib row.names")) getAttrib(x, R_RowNamesSymbol);
    else if (!strcmp(w, "getAttrib absent")) getAttrib(x, R_DimSymbol);
    else if (!strcmp(w, "defineVar bound")) defineVar(install("bound"), x, R_GlobalEnv);
    else if (!strcmp(w, "PROTECT")) { PROTECT(x); UNPROTECT(1); }
    else if (!strcmp(w, "cons")) Rf_cons(x, R_NilValue);
    else if (!strcmp(w, "tryEval constant")) R_tryEval(x, R_GlobalEnv, NULL);
    /* M5 wave 1 L8 parity probes */
    else if (!strcmp(w, "type2char known")) Rf_type2char(INTSXP);
    else if (!strcmp(w, "type2rstr known")) Rf_type2rstr(INTSXP);
    else if (!strcmp(w, "asChar string")) Rf_asChar(x);
    else if (!strcmp(w, "asChar cached real")) Rf_asChar(x);
    else if (!strcmp(w, "installChar known")) Rf_installChar(STRING_ELT(x, 0));
    else if (!strcmp(w, "shallow dup no attrib")) SHALLOW_DUPLICATE_ATTRIB(x, x);
    else if (!strcmp(w, "classgets replace")) Rf_classgets(x, getAttrib(x, R_ClassSymbol));
    else if (!strcmp(w, "classgets remove null")) Rf_classgets(x, R_NilValue);
    else if (!strcmp(w, "namesgets replace")) Rf_namesgets(x, getAttrib(x, R_NamesSymbol));
    else if (!strcmp(w, "namesgets null")) Rf_namesgets(x, R_NilValue);
    else if (!strcmp(w, "makeActiveBinding existing")) R_MakeActiveBinding(install("act_bound"), x, R_GlobalEnv);
    else if (!strcmp(w, "getCCallable hit")) R_GetCCallable("m5probe", "dummy");
    else if (!strcmp(w, "data_class single")) R_data_class(x, TRUE);
    else if (!strcmp(w, "getBindingType")) R_GetBindingType(install("bound"), R_GlobalEnv);
    else if (!strcmp(w, "getRegisteredNamespace known")) R_getRegisteredNamespace("base");
    else if (!strcmp(w, "namespaceSpec base")) R_NamespaceEnvSpec(R_BaseNamespace);
    else if (!strcmp(w, "getAttribCount")) R_getAttribCount(x);
    else if (!strcmp(w, "hasAttrib sym")) R_hasAttrib(x, R_NamesSymbol);
    else if (!strcmp(w, "expandFileName")) R_ExpandFileName("/tmp/foo");
    else if (!strcmp(w, "allocResizable")) R_allocResizableVector(INTSXP, 4);
    else if (!strcmp(w, "duplicateAsResizable")) R_duplicateAsResizable(x);
    else if (!strcmp(w, "allocMatrix")) Rf_allocMatrix(INTSXP, 2, 2);
    else if (!strcmp(w, "mkNamed")) { const char *nms[] = {"a", "b", ""}; Rf_mkNamed(VECSXP, nms); }
    else if (!strcmp(w, "list5")) Rf_list5(x, x, x, x, x);
    else if (!strcmp(w, "list6")) Rf_list6(x, x, x, x, x, x);
    else if (!strcmp(w, "lang5")) Rf_lang5(x, x, x, x, x);
    else if (!strcmp(w, "lang6")) Rf_lang6(x, x, x, x, x, x);
    else if (!strcmp(w, "ScalarRaw")) Rf_ScalarRaw(7);
    else if (!strcmp(w, "ScalarComplex")) { Rcomplex z = {1.0, 2.0}; Rf_ScalarComplex(z); }
    else if (!strcmp(w, "mkClosure")) R_mkClosure(R_NilValue, x, R_GlobalEnv);
    else if (!strcmp(w, "getAttribNames")) R_getAttribNames(x);
    else error("rt_collects_in: no case %s", w);
    R_RunPendingFinalizers();
    return ScalarLogical(*done);
}

/* ---- experiment A's probes (capi corpus pin_premature, pin_extbuf) ---- */

#define N 7
static __thread int done[N];

static void fin(SEXP p)
{
    int *d = (int *) R_ExternalPtrAddr(p);
    if (d) *d = 1;
    R_ClearExternalPtr(p);
}

static int finalized(SEXP p, int i)
{
    PROTECT(p);
    R_RunPendingFinalizers();
    int r = done[i] || R_ExternalPtrAddr(p) == NULL;
    UNPROTECT(1);
    return r;
}

SEXP capi_pp_probe(SEXP renv)
{
    static const char *names[N] = {
        "R_RegisterCFinalizerEx", "Rf_defineVar (R env)", "Rf_cons", "Rf_lang2", "Rf_setAttrib", "R_MakeWeakRef", "Rf_defineVar"};
    SEXP sym = install("probe");
    SEXP val = PROTECT(ScalarInteger(1));
    SEXP env = PROTECT(R_NewEnv(R_EmptyEnv, FALSE, 0));
    int early[N];
    for (int i = 0; i < N; i++) {
        done[i] = 0;
        SEXP p = R_MakeExternalPtr(&done[i], R_NilValue, R_NilValue);
        if (i == 0) {
            R_RegisterCFinalizerEx(p, fin, FALSE);
            early[i] = finalized(p, i);
            continue;
        }
        PROTECT(p);
        R_RegisterCFinalizerEx(p, fin, FALSE);
        UNPROTECT(1);
        switch (i) {
        case 1: Rf_defineVar(sym, p, renv); break;
        case 2: Rf_cons(p, R_NilValue); break;
        case 3: Rf_lang2(sym, p); break;
        case 4: Rf_setAttrib(p, sym, val); break;
        case 5: R_MakeWeakRef(p, R_NilValue, R_NilValue, FALSE); break;
        case 6: Rf_defineVar(sym, p, env); break;
        }
        early[i] = finalized(p, i);
    }
    SEXP out = PROTECT(allocVector(LGLSXP, N));
    SEXP nms = PROTECT(allocVector(STRSXP, N));
    for (int i = 0; i < N; i++) {
        LOGICAL(out)[i] = early[i];
        SET_STRING_ELT(nms, i, mkChar(names[i]));
    }
    setAttrib(out, R_NamesSymbol, nms);
    UNPROTECT(4);
    return out;
}

static __thread void *freed;

static void fin_free(SEXP p)
{
    void *b = R_ExternalPtrAddr(p);
    if (b) {
        freed = b;
        free(b);
    }
    R_ClearExternalPtr(p);
}

SEXP capi_eb_probe(void)
{
    char *buf = malloc(64);
    if (buf == NULL)
        error("capi_eb_probe: out of memory");
    strcpy(buf, "in use");
    freed = NULL;
    SEXP p = R_MakeExternalPtr(buf, R_NilValue, R_NilValue);
    R_RegisterCFinalizerEx(p, fin_free, FALSE);
    R_gc();
    R_RunPendingFinalizers();
    int during = freed == buf;
    int ptr_cleared = TYPEOF(p) == EXTPTRSXP && R_ExternalPtrAddr(p) == NULL;
    SEXP out = PROTECT(allocVector(LGLSXP, 2));
    LOGICAL(out)[0] = during;
    LOGICAL(out)[1] = ptr_cleared;
    SEXP nms = PROTECT(allocVector(STRSXP, 2));
    SET_STRING_ELT(nms, 0, mkChar("freed_while_named"));
    SET_STRING_ELT(nms, 1, mkChar("pointer_cleared"));
    setAttrib(out, R_NamesSymbol, nms);
    UNPROTECT(2);
    return out;
}

/* Quiet C reads and the paths that must still run machine entries. */
SEXP rt_quiet_attr(SEXP x, SEXP name)
{
    return Rf_getAttrib(x, name);
}

SEXP rt_quiet_mutate(SEXP name, SEXP val)
{
    SEXP x = PROTECT(Rf_allocVector(VECSXP, 0));
    Rf_setAttrib(x, name, val);
    SEXP sym = Rf_install("probe");
    if (Rf_getAttrib(x, sym) != val)
        Rf_error("setAttrib lost the value");
    SEXP a = PROTECT(Rf_cons(R_NamesSymbol, R_NilValue));
    SET_TAG(a, sym);
    SET_ATTRIB(x, a);
    SEXP y = Rf_getAttrib(x, sym);
    UNPROTECT(2);
    return Rf_ScalarLogical(y == R_NamesSymbol);
}

SEXP rt_quiet_coerce(SEXP x, SEXP op)
{
    switch (INTEGER(op)[0]) {
    case 0: return Rf_ScalarInteger(Rf_asInteger(x));
    case 1: return Rf_ScalarReal(Rf_asReal(x));
    case 2: return Rf_ScalarLogical(Rf_asLogical(x));
    default: return Rf_ScalarLogical(Rf_asBool(x));
    }
}

SEXP rt_quiet_cache(SEXP op)
{
    switch (INTEGER(op)[0]) {
    case 0: return Rf_install("");
    case 1: {
        char buf[10002];
        memset(buf, 'x', sizeof buf - 1);
        buf[sizeof buf - 1] = 0;
        return Rf_install(buf);
    }
    case 2: return Rf_mkCharLenCE("a\0b", 3, CE_UTF8);
    case 3: return Rf_mkCharLenCE("x", -1, CE_NATIVE);
    }
    SEXP sym = Rf_install("rt_quiet_new_symbol");
    if (sym != Rf_install("rt_quiet_new_symbol"))
        Rf_error("symbol cache miss");
    SEXP x = PROTECT(Rf_mkCharLenCE("rt_quiet_new_char", 17, CE_UTF8));
    for (int enc = CE_NATIVE; enc <= CE_BYTES; ++enc) {
        if (Rf_mkCharLenCE("rt_quiet_new_char", 17, enc) != x ||
            Rf_mkCharLenCE("", 0, enc) != R_BlankString)
            Rf_error("ASCII cache miss");
    }
    UNPROTECT(1);
    return Rf_ScalarLogical(TRUE);
}

SEXP rt_home_interrupt(void)
{
    R_CheckUserInterrupt();
    return R_NilValue;
}

SEXP rt_home_install(void)
{
    return Rf_install("names");
}

SEXP rt_home_get_attrib(void)
{
    return Rf_getAttrib(R_NilValue, R_NamesSymbol);
}

/* ---- misuse: objects of another isolate, exports with no isolate ----- */

/* (process-wide on purpose: the misuse is across isolates) */
static SEXP stash;

SEXP rt_stash(void)
{
    stash = PROTECT(ScalarInteger(7));
    R_PreserveObject(stash);
    UNPROTECT(1);
    return R_NilValue;
}

SEXP rt_use_stash(void)
{
    return Rf_cons(stash, R_NilValue);
}

/* called directly, not through .Call: no isolate runs C code here */
SEXP rt_outside(void)
{
    return ScalarInteger(1);
}

/* called directly on the thread that made the isolate, outside any native
 * entry: robigo_cg names the isolate (its home), and no C segment is open */
SEXP rt_home_alloc_vector(void)
{
    return Rf_allocVector(INTSXP, 1);
}

SEXP rt_home_scalar_logical(void)
{
    return Rf_ScalarLogical(1);
}

/* errors from accessors and the protect stack */
SEXP rt_integer_of(SEXP x)
{
    return ScalarInteger(INTEGER(x)[0]);
}

SEXP rt_leave_protected(void)
{
    PROTECT(ScalarInteger(1));
    return R_NilValue;
}

SEXP rt_over_unprotect(void)
{
    UNPROTECT(1);
    return R_NilValue;
}

SEXP rt_unprotect_n(SEXP n)
{
    UNPROTECT(asInteger(n));
    return R_NilValue;
}

SEXP rt_unprotect_underflow_then_protect(void)
{
    /* Underflow by 1 (within logical evaluator top): R_PPStackTop must stay 0. */
    UNPROTECT(1);
    if (robigo_cg->R_PPStackTop != 0)
        error("expected R_PPStackTop == 0 after underflow, got %d", robigo_cg->R_PPStackTop);

    /* PROTECT_WITH_INDEX after underflow must store at slot 0 (ipx == 0 >= 0)
     * and keep the object precisely GC-rooted (verified via weakref after
     * clearing the C local and forcing R_gc()). */
    PROTECT_INDEX ipx = -99;
    SEXP key = R_MakeExternalPtr((void *) 0x1234, R_NilValue, R_NilValue);
    PROTECT_WITH_INDEX(key, &ipx);
    if (ipx != 0 || robigo_cg->R_PPStackTop != 1)
        error("expected ipx == 0 and R_PPStackTop == 1, got ipx=%d top=%d", ipx, robigo_cg->R_PPStackTop);
    SEXP wr = PROTECT(R_MakeWeakRef(key, ScalarInteger(123), R_NilValue, FALSE));
    key = R_NilValue;
    R_gc();
    if (R_WeakRefKey(wr) == R_NilValue || R_ExternalPtrAddr(R_WeakRefKey(wr)) != (void *) 0x1234)
        error("weakref key was not precisely rooted in R_PPStack[0] after underflow");

    /* REPROTECT at ipx == 0 must succeed, and Rf_unprotect_ptr must find and remove it. */
    SEXP y = ScalarInteger(42);
    REPROTECT(y, ipx);
    Rf_unprotect_ptr(y);
    UNPROTECT(1); /* pop wr */
    if (robigo_cg->R_PPStackTop != 0)
        error("expected R_PPStackTop == 0 at exit, got %d", robigo_cg->R_PPStackTop);
    return y;
}

SEXP rt_unprotect_underflow_then_error(void)
{
    UNPROTECT(1);
    error("underflow boom");
    return R_NilValue;
}

SEXP rt_unprotect_ptr_when_negative(void)
{
    UNPROTECT(1);
    Rf_unprotect_ptr(R_NilValue);
    return R_NilValue;
}

extern void R_signal_reprotect_error(PROTECT_INDEX i);

SEXP rt_signal_reprotect_error(SEXP i)
{
    R_signal_reprotect_error(asInteger(i));
    return R_NilValue;
}

SEXP rt_warn(void)
{
    warning("a warning from C: %d", 3);
    return ScalarInteger(1);
}

/* R_UnwindProtect with R_NilValue for its continuation (not the NULL that
 * asks for one) */
static SEXP nil_cont_fun(void *data)
{
    (void) data;
    logmsg("fun");
    return R_NilValue;
}

static void nil_cont_clean(void *data, Rboolean jump)
{
    (void) data;
    (void) jump;
    logmsg("cleanup");
}

SEXP rt_unwind_nil(void)
{
    return R_UnwindProtect(nil_cont_fun, NULL, nil_cont_clean, NULL, R_NilValue);
}

/* n x's, for error() and Rprintf() of long texts (an R_alloc block: the
 * tests' sessions run on several threads at once) */
static const char *xs(SEXP n)
{
    int k = asInteger(n);
    if (k == NA_INTEGER || k < 0)
        k = 0;
    char *text = R_alloc((size_t) k + 1, 1);
    memset(text, 'x', (size_t) k);
    text[k] = '\0';
    return text;
}

SEXP rt_error_n(SEXP n)
{
    error("%s", xs(n));
    return R_NilValue;
}

SEXP rt_print_n(SEXP n)
{
    Rprintf("%s", xs(n));
    return R_NilValue;
}

/* A package ALTREP integer of length 1 with no other method (a class per
   call: each test's isolate has its own registry). */
static R_xlen_t one_length(SEXP x)
{
    return 1;
}

SEXP rt_altrep_one(void)
{
    R_altrep_class_t c = R_make_altinteger_class("rt_one", "rtcapi", NULL);
    R_set_altrep_Length_method(c, one_length);
    return R_new_altrep(c, R_NilValue, R_NilValue);
}

/* coerceVector to a type code from R (one too large for any SEXPTYPE) */
SEXP rt_coerce_to(SEXP x, SEXP type)
{
    return coerceVector(x, (SEXPTYPE) asReal(type));
}

/* allocVector(type, n) with the caller's type code */
SEXP rt_alloc_type(SEXP type, SEXP n)
{
    return allocVector((SEXPTYPE) asReal(type), (R_xlen_t) asReal(n));
}

/* The package classes' Length method over data1; it counts its calls in
   data2, an integer scalar (rt_altrep_length_calls: per object, so tests
   running in parallel do not share the count). */
/* A new instance of class `c` over `v`, its count at 0. */
static SEXP new_counted(R_altrep_class_t c, SEXP v)
{
    SEXP n = PROTECT(ScalarInteger(0));
    SEXP r = R_new_altrep(c, v, n);
    UNPROTECT(1);
    return r;
}

static R_xlen_t data1_length(SEXP x)
{
    SEXP n = R_altrep_data2(x);
    INTEGER(n)[0]++;
    return XLENGTH(R_altrep_data1(x));
}
static SEXP str_elt(SEXP x, R_xlen_t i) { return STRING_ELT(R_altrep_data1(x), i); }

/* A package ALTSTRING over the character vector `v`, its Length and Elt
   methods reading it (B's probe class). */
SEXP rt_altrep_str(SEXP v)
{
    R_altrep_class_t c = R_make_altstring_class("rt_str", "rtcapi", NULL);
    R_set_altrep_Length_method(c, data1_length);
    R_set_altstring_Elt_method(c, str_elt);
    return new_counted(c, v);
}

/* Package ALTINTEGER, ALTREAL and ALTLIST classes over the vector `v`, the
   same way (the attribute setters' cases). */

/* How many times `x`'s Length method ran since the last call. */
SEXP rt_altrep_length_calls(SEXP x)
{
    SEXP n = R_altrep_data2(x);
    int c = INTEGER(n)[0];
    INTEGER(n)[0] = 0;
    return ScalarInteger(c);
}
static int int_elt(SEXP x, R_xlen_t i) { return INTEGER_ELT(R_altrep_data1(x), i); }
static double real_elt(SEXP x, R_xlen_t i) { return REAL_ELT(R_altrep_data1(x), i); }
static SEXP list_elt(SEXP x, R_xlen_t i) { return VECTOR_ELT(R_altrep_data1(x), i); }

SEXP rt_altrep_int(SEXP v)
{
    R_altrep_class_t c = R_make_altinteger_class("rt_int", "rtcapi", NULL);
    R_set_altrep_Length_method(c, data1_length);
    R_set_altinteger_Elt_method(c, int_elt);
    return new_counted(c, v);
}

SEXP rt_altrep_real(SEXP v)
{
    R_altrep_class_t c = R_make_altreal_class("rt_real", "rtcapi", NULL);
    R_set_altrep_Length_method(c, data1_length);
    R_set_altreal_Elt_method(c, real_elt);
    return new_counted(c, v);
}

SEXP rt_altrep_list(SEXP v)
{
    R_altrep_class_t c = R_make_altlist_class("rt_list", "rtcapi", NULL);
    R_set_altrep_Length_method(c, data1_length);
    R_set_altlist_Elt_method(c, list_elt);
    return new_counted(c, v);
}

/* Package ALTREP whose Serialized_state allocates a fresh vector (triggers GC
   under gctorture/ROBIGO_GC_MOVE=1) and counts calls in data2. */
static SEXP ser_alloc_state(SEXP x)
{
    SEXP n = R_altrep_data2(x);
    INTEGER(n)[0]++;
    SEXP st = PROTECT(allocVector(INTSXP, 2));
    INTEGER(st)[0] = 11;
    INTEGER(st)[1] = 22;
    UNPROTECT(1);
    return st;
}
static SEXP ser_alloc_unserialize(SEXP cls, SEXP state)
{
    return state;
}

SEXP rt_altrep_ser_alloc(void)
{
    R_altrep_class_t c = R_make_altinteger_class("rt_ser_alloc", "rtcapi", NULL);
    R_set_altrep_Length_method(c, data1_length);
    R_set_altrep_Serialized_state_method(c, ser_alloc_state);
    R_set_altrep_Unserialize_method(c, ser_alloc_unserialize);
    SEXP d1 = PROTECT(allocVector(INTSXP, 2));
    INTEGER(d1)[0] = 11;
    INTEGER(d1)[1] = 22;
    SEXP r = new_counted(c, d1);
    UNPROTECT(1);
    return r;
}

/* ---- printing external pointers and weak references ------------------- */

/* an external pointer to the address `addr` (a double), its tag and
 * protected value R_NilValue (pointers_and_weak_references_print) */
SEXP rt_extptr(SEXP addr)
{
    return R_MakeExternalPtr((void *)(uintptr_t)asReal(addr), R_NilValue, R_NilValue);
}

/* a weak reference whose key, value and finalizer are R_NilValue
 * (pointers_and_weak_references_print) */
SEXP rt_weakref(void)
{
    return R_MakeWeakRef(R_NilValue, R_NilValue, R_NilValue, FALSE);
}

/* #1073: an element C reads out of a payload (DATAPTR_RO(x)[i], not
 * VECTOR_ELT) and keeps in a static across a collection is C's: under
 * ROBIGO_GC_MOVE=1 it must not move. (A static: the collector scans the C
 * stack conservatively, so a local would pin it anyway; the read is in a
 * function of its own, so no frame of the caller holds it.) `how` picks
 * the accessor: 0 DATAPTR_RO, 1 DATAPTR, 2 DATAPTR_OR_NULL. */
/* (R 4.6's headers declare DATAPTR only for some builds: memory.c's) */
void *(DATAPTR)(SEXP x);

static __thread SEXP payload_kept;

static __attribute__((noinline)) void payload_keep(SEXP x, int how, R_xlen_t i)
{
    const SEXP *p;
    switch (how) {
    case 1: p = (const SEXP *) DATAPTR(x); break;
    case 2: p = (const SEXP *) DATAPTR_OR_NULL(x); break;
    default: p = (const SEXP *) DATAPTR_RO(x); break;
    }
    /* (an own ALTREP's DATAPTR_OR_NULL before it is expanded) */
    if (p == NULL)
        error("payload_keep: accessor %d gave no payload", how);
    payload_kept = p[i];
}

/* x's first element, kept: TRUE when the one read after a collection is it */
SEXP rt_payload_element_stays(SEXP x, SEXP how)
{
    payload_keep(x, INTEGER(how)[0], 0);
    R_gc();
    SEXP now = TYPEOF(x) == STRSXP ? STRING_ELT(x, 0) : VECTOR_ELT(x, 0);
    int same = now == payload_kept;
    payload_kept = NULL;
    return ScalarLogical(same);
}

/* a weak reference's value (its payload's second slot), kept: R_MakeWeakRef
 * stores a copy of a bound `value`, which nothing else has seen */
SEXP rt_weakref_value_stays(SEXP value, SEXP how)
{
    SEXP key = PROTECT(R_MakeExternalPtr(NULL, R_NilValue, R_NilValue));
    SEXP w = PROTECT(R_MakeWeakRef(key, value, R_NilValue, FALSE));
    payload_keep(w, INTEGER(how)[0], 1);
    R_gc();
    int same = R_WeakRefValue(w) == payload_kept;
    payload_kept = NULL;
    UNPROTECT(2);
    return ScalarLogical(same);
}

/* ---- the late freeze (tests/late_freeze.rs) ----------------------------- */

/* R_DeviceSymbol, a symbol slot robigo-rt's own code never reads back (its
 * Rust reads its own symbol table, not the C API's slots), as a native's
 * store: `v` replaces the slot's original, which is kept */
static __thread SEXP slot_original;
static __thread SEXP slot_weak;

SEXP rt_slot_store(SEXP v)
{
    if (slot_original != NULL)
        error("rt_slot_store: the slot holds a store already (rt_slot_restore first)");
    slot_original = R_DeviceSymbol;
    R_DeviceSymbol = v;
    return R_NilValue;
}

/* the slot's original back */
SEXP rt_slot_restore(void)
{
    if (slot_original == NULL)
        error("rt_slot_restore: no rt_slot_store to undo");
    R_DeviceSymbol = slot_original;
    slot_original = NULL;
    return R_NilValue;
}

/* a weak reference keyed on the compiled body (BCODESXP) of the closure in
 * the slot, kept: FALSE (none made) if the body is not compiled */
SEXP rt_slot_watch(void)
{
    SEXP b = R_ClosureBody(R_DeviceSymbol);
    if (TYPEOF(b) != BCODESXP)
        return ScalarLogical(FALSE);
    if (slot_weak != NULL)
        error("rt_slot_watch: a body is watched already (rt_slot_unwatch first)");
    slot_weak = R_MakeWeakRef(b, R_NilValue, R_NilValue, FALSE);
    R_PreserveObject(slot_weak);
    return ScalarLogical(TRUE);
}

/* whether the watched body died: its weak reference's key is gone (the
 * reference stays watched) */
SEXP rt_slot_watched_dead(void)
{
    if (slot_weak == NULL)
        error("rt_slot_watched_dead: nothing watched (rt_slot_watch was not called, or found no compiled body)");
    return ScalarLogical(R_WeakRefKey(slot_weak) == R_NilValue);
}

/* the weak reference released */
SEXP rt_slot_unwatch(void)
{
    if (slot_weak == NULL)
        error("rt_slot_unwatch: nothing watched");
    R_ReleaseObject(slot_weak);
    slot_weak = NULL;
    return R_NilValue;
}

/* C's writable DATAPTR of `x`, nothing written */
SEXP rt_dataptr_touch(SEXP x)
{
    (void) DATAPTR(x);
    return R_NilValue;
}

/* a fresh external pointer, protecting a copy of double `v`, written into
 * list `x`'s first element through DATAPTR, without the barrier: the new
 * element's only strong edge. A weak reference keyed on it (kept) watches
 * it. */
static __thread SEXP fresh_weak;
SEXP rt_dataptr_write_fresh(SEXP x, SEXP v)
{
    if (fresh_weak != NULL)
        error("rt_dataptr_write_fresh: a written element is watched already (rt_dataptr_fresh_dead first)");
    SEXP d = PROTECT(ScalarReal(REAL(v)[0]));
    SEXP c = PROTECT(R_MakeExternalPtr(NULL, R_NilValue, d));
    fresh_weak = R_MakeWeakRef(c, R_NilValue, R_NilValue, FALSE);
    R_PreserveObject(fresh_weak);
    ((SEXP *) DATAPTR(x))[0] = c;
    UNPROTECT(2);
    return R_NilValue;
}

/* whether the element `rt_dataptr_write_fresh` wrote died: its weak
 * reference's key is gone; the reference is released */
SEXP rt_dataptr_fresh_dead(void)
{
    if (fresh_weak == NULL)
        error("rt_dataptr_fresh_dead: nothing watched (rt_dataptr_write_fresh was not called, or its answer was read)");
    int dead = R_WeakRefKey(fresh_weak) == R_NilValue;
    R_ReleaseObject(fresh_weak);
    fresh_weak = NULL;
    return ScalarLogical(dead);
}

/* the value external pointer `p` protects */
SEXP rt_extptr_prot(SEXP p)
{
    return R_ExternalPtrProtected(p);
}

/* SET_VECTOR_ELT(x, 0, v) */
SEXP rt_set_first(SEXP x, SEXP v)
{
    if (TYPEOF(x) != VECSXP || XLENGTH(x) < 1)
        error("rt_set_first: x must be a non-empty list");
    SET_VECTOR_ELT(x, 0, v);
    return R_NilValue;
}

/* ---- R 4.6.2 envir / binding / dot / unique C API exports ---------------- */

SEXP rt_is_pkg_env(SEXP env)
{
    return ScalarLogical(R_IsPackageEnv(env));
}

SEXP rt_pkg_env_name(SEXP env)
{
    return R_PackageEnvName(env);
}

SEXP rt_active_binding_fn(SEXP sym, SEXP env)
{
    return R_ActiveBindingFunction(sym, env);
}

SEXP rt_delayed_binding_expr(SEXP sym, SEXP env)
{
    return R_DelayedBindingExpression(sym, env);
}

SEXP rt_delayed_binding_env(SEXP sym, SEXP env)
{
    return R_DelayedBindingEnvironment(sym, env);
}

SEXP rt_forced_binding_expr(SEXP sym, SEXP env)
{
    return R_ForcedBindingExpression(sym, env);
}

SEXP rt_get_dot_type(SEXP idx, SEXP env)
{
    return ScalarInteger((int) R_GetDotType(asInteger(idx), env));
}

SEXP rt_dot_delayed_expr(SEXP idx, SEXP env)
{
    return R_DotDelayedExpression(asInteger(idx), env);
}

SEXP rt_dot_delayed_env(SEXP idx, SEXP env)
{
    return R_DotDelayedEnvironment(asInteger(idx), env);
}

SEXP rt_dot_forced_expr(SEXP idx, SEXP env)
{
    return R_DotForcedExpression(asInteger(idx), env);
}

SEXP rt_env_symbols(SEXP env)
{
    return R_envSymbols(env);
}

SEXP rt_ls_internal3(SEXP env, SEXP all, SEXP sorted)
{
    return R_lsInternal3(env, asLogical(all), asLogical(sorted));
}

SEXP rt_any_duplicated(SEXP x, SEXP from_last)
{
    return ScalarInteger((int) Rf_any_duplicated(x, asLogical(from_last)));
}

SEXP rt_any_duplicated3(SEXP x, SEXP incomp, SEXP from_last)
{
    return ScalarInteger((int) Rf_any_duplicated3(x, incomp, asLogical(from_last)));
}

static void check_cons_like(SEXP x, const char *who)
{
    int t = TYPEOF(x);
    if (t != LISTSXP && t != LANGSXP && t != CLOSXP && t != DOTSXP)
        error("%s: x must be a pairlist, language object, closure or dots", who);
}

SEXP rt_setcar(SEXP x, SEXP v)
{
    check_cons_like(x, "rt_setcar");
    return SETCAR(x, v);
}

SEXP rt_setcdr(SEXP x, SEXP v)
{
    check_cons_like(x, "rt_setcdr");
    return SETCDR(x, v);
}

SEXP rt_set_tag(SEXP x, SEXP v)
{
    check_cons_like(x, "rt_set_tag");
    SET_TAG(x, v);
    return v;
}

/* #1272: shared-object header mutation guards in api.c */
extern int OBJECT(SEXP x);
extern void SET_OBJECT(SEXP x, int v);
extern int IS_S4_OBJECT(SEXP x);
extern void SET_S4_OBJECT(SEXP x);
extern void UNSET_S4_OBJECT(SEXP x);
extern void SET_TYPEOF(SEXP x, int v);

static SEXP shared_const(int which)
{
    switch (which) {
    case 0: return R_NilValue;
    case 1: return NA_STRING;
    case 2: return R_BlankString;
    case 3: return R_UnboundValue;
    case 4: return R_MissingArg;
    default: error("unknown shared const %d", which);
    }
}

SEXP rt_mutate_shared(SEXP which_s, SEXP op_s)
{
    int which = asInteger(which_s);
    int op = asInteger(op_s);
    SEXP x = shared_const(which);
    switch (op) {
    case 0: SET_OBJECT(x, 1); break;
    case 1: SET_OBJECT(x, 0); break;
    case 2: SET_S4_OBJECT(x); break;
    case 3: UNSET_S4_OBJECT(x); break;
    case 4: SET_TYPEOF(x, INTSXP); break;
    default: error("unknown op %d", op);
    }
    return ScalarInteger((OBJECT(x) ? 1 : 0) | (IS_S4_OBJECT(x) ? 2 : 0));
}

/* #1272: nested C callbacks (R_ToplevelExec + C finalizer + ALTREP + console/event
 * reentry) under moving GC (ROBIGO_GC_MOVE=1) and Rf_error. */
static int g_fin_ran = 0;
static int g_alt_ran = 0;

static void stress_finalizer(SEXP ptr)
{
    SEXP v = PROTECT(allocVector(INTSXP, 8));
    for (int i = 0; i < 8; i++) INTEGER(v)[i] = i + 1;
    Rprintf("fin:%d\n", INTEGER(v)[7]);
    g_fin_ran++;
    UNPROTECT(1);
    (void) ptr;
}

static R_xlen_t stress_alt_length(SEXP x)
{
    (void) x;
    return 2;
}

static int stress_alt_elt(SEXP x, R_xlen_t i)
{
    SEXP env = R_altrep_data1(x);
    /* Allocate + trigger moving GC from inside the package ALTREP method */
    SEXP tmp = PROTECT(allocVector(INTSXP, 16));
    for (int k = 0; k < 16; k++) INTEGER(tmp)[k] = k + (int) i;
    SEXP gc_call = PROTECT(lang1(install("gc")));
    eval(gc_call, env);
    UNPROTECT(1);
    g_alt_ran++;
    if (i == 1) {
        UNPROTECT(1);
        error("altrep-elt-boom");
    }
    int ans = 700 + INTEGER(tmp)[15];
    UNPROTECT(1);
    return ans;
}

SEXP rt_stress_altrep(SEXP env)
{
    static R_altrep_class_t cls;
    static int init = 0;
    if (!init) {
        cls = R_make_altinteger_class("rt_stress_alt", "rtcapi", NULL);
        R_set_altrep_Length_method(cls, stress_alt_length);
        R_set_altinteger_Elt_method(cls, stress_alt_elt);
        init = 1;
    }
    return R_new_altrep(cls, env, R_NilValue);
}

struct nested_cb_ctx {
    SEXP env;
    SEXP fail_fn;
    SEXP alt;
    int depth;
};

static void nested_toplevel_body(void *data)
{
    struct nested_cb_ctx *ctx = (struct nested_cb_ctx *) data;
    SEXP v = PROTECT(allocVector(REALSXP, 32));
    for (int i = 0; i < 32; i++) REAL(v)[i] = (double) (i + ctx->depth);
    Rprintf("lvl:%d\n", ctx->depth);

    /* Invoke package ALTREP method (allocates + triggers moving GC) inside callback */
    int elt0 = INTEGER_ELT(ctx->alt, 0);
    if (elt0 != 715)
        error("unexpected ALTREP elt0: %d", elt0);

    /* Register an external pointer with a C finalizer that allocates + prints */
    SEXP ep = PROTECT(R_MakeExternalPtr((void *) 0x1234, R_NilValue, R_NilValue));
    R_RegisterCFinalizerEx(ep, stress_finalizer, TRUE);
    UNPROTECT(1); /* ep is now unreachable */

    /* Trigger GC from inside the nested C callback */
    SEXP gc_call = PROTECT(lang1(install("gc")));
    eval(gc_call, ctx->env);
    UNPROTECT(1);

    if (ctx->depth > 0) {
        struct nested_cb_ctx inner = *ctx;
        inner.depth = ctx->depth - 1;
        Rboolean ok = R_ToplevelExec(nested_toplevel_body, &inner);
        /* Innermost raises Rf_error so R_ToplevelExec returns FALSE */
        if (inner.depth == 0 && ok)
            error("expected innermost R_ToplevelExec to catch Rf_error");
        /* Confirm v survived moving GC across nested R_ToplevelExec */
        if (REAL(v)[31] != (double) (31 + ctx->depth))
            error("vector corrupted across nested callback GC");
        UNPROTECT(1);
        return;
    }

    UNPROTECT(1);
    /* Innermost depth == 0 calls back into R which triggers Rf_error */
    SEXP call = PROTECT(lang1(ctx->fail_fn));
    eval(call, ctx->env);
    UNPROTECT(1);
}

SEXP rt_nested_callback_stress(SEXP env, SEXP fail_fn, SEXP alt)
{
    g_fin_ran = 0;
    g_alt_ran = 0;
    struct nested_cb_ctx ctx = { env, fail_fn, alt, 2 };
    Rboolean ok = R_ToplevelExec(nested_toplevel_body, &ctx);
    if (!ok)
        error("outer R_ToplevelExec should have succeeded");
    SEXP gc_call = PROTECT(lang1(install("gc")));
    eval(gc_call, env);
    UNPROTECT(1);
    SEXP ans = PROTECT(allocVector(INTSXP, 2));
    INTEGER(ans)[0] = g_fin_ran;
    INTEGER(ans)[1] = g_alt_ran;
    UNPROTECT(1);
    return ans;
}

/* #1273: exercise XLENGTH, LENGTH, STRING_ELT, DATAPTR_OR_NULL, SET_STRING_ELT
 * on a runtime-owned allocating ALTREP (DeferredString: OWN_ALTREP without
 * CompactSeq storage). */
SEXP rt_deferred_string_ops(SEXP ds)
{
    int is_alt = ALTREP(ds);
    R_xlen_t xlen = XLENGTH(ds);
    int len = LENGTH(ds);
    int null_before = (DATAPTR_OR_NULL(ds) == NULL) ? 1 : 0;
    SEXP e0 = PROTECT(STRING_ELT(ds, 0));
    SEXP e_last = PROTECT(STRING_ELT(ds, xlen - 1));
    SET_STRING_ELT(ds, 1, mkChar("c_edited"));
    int nonnull_after = (DATAPTR_OR_NULL(ds) != NULL) ? 1 : 0;
    SEXP e1 = PROTECT(STRING_ELT(ds, 1));
    SEXP out = PROTECT(allocVector(STRSXP, 7));
    char buf[64];
    snprintf(buf, sizeof(buf), "%d", is_alt);
    SET_STRING_ELT(out, 0, mkChar(buf));
    snprintf(buf, sizeof(buf), "%lld", (long long) xlen);
    SET_STRING_ELT(out, 1, mkChar(buf));
    snprintf(buf, sizeof(buf), "%d", len);
    SET_STRING_ELT(out, 2, mkChar(buf));
    snprintf(buf, sizeof(buf), "%d:%d", null_before, nonnull_after);
    SET_STRING_ELT(out, 3, mkChar(buf));
    SET_STRING_ELT(out, 4, e0);
    SET_STRING_ELT(out, 5, e1);
    SET_STRING_ELT(out, 6, e_last);
    UNPROTECT(4);
    return out;
}

SEXP rt_integer_elt_call(SEXP x, SEXP idx)
{
    return ScalarInteger(INTEGER_ELT(x, (R_xlen_t) asInteger(idx)));
}

SEXP rt_copy_vector_call(SEXP dst, SEXP src)
{
    Rf_copyVector(dst, src);
    return dst;
}

/* ---- C1: GEaddDevice[2[f]], GEdestroyDevDesc, device limits, glyph C-API ---- */

static __thread char ge_init_seen_dev[128];
static __thread char ge_init_seen_fp[128];
static __thread char ge_activate_seen_dev[128];
static __thread char ge_activate_seen_fp[128];
static __thread int ge_save_state_count;
static __thread int ge_finalise_count;
static __thread int ge_close_count;
static __thread int ge_deactivate_count;
static __thread int ge_sys_marker_val;
static __thread pGEDevDesc ge_closing_gdd;
static __thread int ge_closing_expected_num;
static __thread int ge_close_saw_num;
static __thread pGEDevDesc ge_close_saw_gdd;
static __thread int ge_fin_saw_num;
static __thread pGEDevDesc ge_fin_saw_gdd;
static __thread pGEDevDesc ge_reentrant_gdd;
static __thread int ge_reentrant_num;

static void capture_dot_device(char *dev_buf, size_t dev_sz, char *fp_buf, size_t fp_sz)
{
    dev_buf[0] = '\0';
    fp_buf[0] = '\0';
    SEXP d = Rf_findVarInFrame(R_BaseEnv, install(".Device"));
    if (d != R_UnboundValue && TYPEOF(d) == STRSXP && LENGTH(d) > 0) {
        snprintf(dev_buf, dev_sz, "%s", CHAR(STRING_ELT(d, 0)));
        SEXP fp = getAttrib(d, install("filepath"));
        if (fp != R_NilValue && TYPEOF(fp) == STRSXP && LENGTH(fp) > 0) {
            snprintf(fp_buf, fp_sz, "%s", CHAR(STRING_ELT(fp, 0)));
        }
    }
}

static SEXP mock_ge_system_cb(GEevent event, pGEDevDesc dd, SEXP data)
{
    (void) data;
    if (event == GE_InitState) {
        capture_dot_device(ge_init_seen_dev, sizeof(ge_init_seen_dev), ge_init_seen_fp, sizeof(ge_init_seen_fp));
        for (int i = 0; i < MAX_GRAPHICS_SYSTEMS; i++) {
            if (dd->gesd[i] != NULL && dd->gesd[i]->callback == mock_ge_system_cb) {
                dd->gesd[i]->systemSpecific = &ge_sys_marker_val;
            }
        }
    } else if (event == GE_SaveState) {
        ge_save_state_count++;
    } else if (event == GE_FinaliseState) {
        ge_finalise_count++;
        if (ge_closing_gdd != NULL && dd == ge_closing_gdd) {
            ge_fin_saw_num = GEdeviceNumber(dd);
            ge_fin_saw_gdd = GEgetDevice(ge_closing_expected_num);
        }
        for (int i = 0; i < MAX_GRAPHICS_SYSTEMS; i++) {
            if (dd->gesd[i] != NULL && dd->gesd[i]->callback == mock_ge_system_cb) {
                dd->gesd[i]->systemSpecific = NULL;
            }
        }
    }
    return R_NilValue;
}

static void mock_dev_activate(pDevDesc dd)
{
    (void) dd;
    capture_dot_device(
        ge_activate_seen_dev, sizeof(ge_activate_seen_dev), ge_activate_seen_fp, sizeof(ge_activate_seen_fp));
}

static void mock_dev_deactivate(pDevDesc dd)
{
    (void) dd;
    ge_deactivate_count++;
}

static void mock_dev_close(pDevDesc dd)
{
    ge_close_count++;
    if (dd && dd->deviceSpecific != NULL) {
        free(dd->deviceSpecific);
        dd->deviceSpecific = NULL;
    }
}

static pGEDevDesc make_mock_device(int with_specific)
{
    pDevDesc dd = GEcreateDD();
    dd->activate = mock_dev_activate;
    dd->deactivate = mock_dev_deactivate;
    dd->close = mock_dev_close;
    dd->displayListOn = TRUE;
    if (with_specific) {
        int *p = (int *) calloc(1, sizeof(int));
        if (p == NULL) {
            GEfreeDD(dd);
            Rf_error("out of memory");
        }
        *p = 42;
        dd->deviceSpecific = p;
    }
    return GEcreateDevDesc(dd);
}

SEXP rt_ge_version(void)
{
    return ScalarInteger(R_GE_getVersion());
}

SEXP rt_ge_device_lifecycle_test(void)
{
    int sys_idx = -1;
    GEregisterSystem(mock_ge_system_cb, &sys_idx);
    if (sys_idx < 0 || sys_idx >= MAX_GRAPHICS_SYSTEMS)
        error("bad sys_idx: %d", sys_idx);

    ge_save_state_count = 0;
    ge_finalise_count = 0;
    ge_close_count = 0;
    ge_deactivate_count = 0;
    ge_sys_marker_val = 0x123456;

    /* 1. GEaddDevice2 sets .Device BEFORE GE_InitState and dev->activate, and calls GEinitDisplayList */
    pGEDevDesc gdd1 = make_mock_device(1);
    GEaddDevice2(gdd1, "mock_svg");

    if (strcmp(ge_init_seen_dev, "mock_svg") != 0)
        error("GE_InitState saw .Device='%s', expected 'mock_svg'", ge_init_seen_dev);
    if (strcmp(ge_activate_seen_dev, "mock_svg") != 0)
        error("activate saw .Device='%s', expected 'mock_svg'", ge_activate_seen_dev);
    if (ge_save_state_count != 1)
        error("GEaddDevice2 save_state_count=%d, expected 1", ge_save_state_count);

    int devnum1 = GEdeviceNumber(gdd1);
    if (devnum1 != curDevice() || devnum1 != 1)
        error("GEdeviceNumber(gdd1)=%d, curDevice=%d", devnum1, curDevice());
    if (GEdeviceNumber(NULL) != 0)
        error("GEdeviceNumber(NULL) != 0");
    if (GEgetDevice(devnum1) != gdd1)
        error("GEgetDevice mismatch");

    /* GEsystemState valid + bounds/null safety */
    if (GEsystemState(gdd1, sys_idx) != &ge_sys_marker_val)
        error("GEsystemState returned wrong pointer");
    if (GEsystemState(NULL, 0) != NULL)
        error("GEsystemState(NULL, 0) != NULL");
    if (GEsystemState(gdd1, -1) != NULL)
        error("GEsystemState(gdd1, -1) != NULL");
    if (GEsystemState(gdd1, MAX_GRAPHICS_SYSTEMS) != NULL)
        error("GEsystemState(gdd1, MAX_GRAPHICS_SYSTEMS) != NULL");
    int unused_sys = (sys_idx + 1 < MAX_GRAPHICS_SYSTEMS) ? sys_idx + 1 : 0;
    if (unused_sys != sys_idx && GEsystemState(gdd1, unused_sys) != NULL)
        error("GEsystemState on unregistered slot != NULL");

    /* 2. GEaddDevice2f sets .Device + filepath attribute BEFORE GE_InitState and dev->activate */
    pGEDevDesc gdd2 = make_mock_device(1);
    GEaddDevice2f(gdd2, "mock_pdf", "/tmp/c1_test.pdf");
    if (strcmp(ge_init_seen_dev, "mock_pdf") != 0 || strcmp(ge_init_seen_fp, "/tmp/c1_test.pdf") != 0)
        error("GEaddDevice2f GE_InitState saw '%s' / '%s'", ge_init_seen_dev, ge_init_seen_fp);
    if (strcmp(ge_activate_seen_dev, "mock_pdf") != 0 || strcmp(ge_activate_seen_fp, "/tmp/c1_test.pdf") != 0)
        error("GEaddDevice2f activate saw '%s' / '%s'", ge_activate_seen_dev, ge_activate_seen_fp);
    if (ge_deactivate_count != 1)
        error("expected old device deactivated once, got %d", ge_deactivate_count);
    if (ge_save_state_count != 2)
        error("GEaddDevice2f save_state_count=%d, expected 2", ge_save_state_count);

    /* 3. GEaddDevice2 with NULL name maps to "" */
    pGEDevDesc gdd3 = make_mock_device(1);
    GEaddDevice2(gdd3, NULL);
    if (strcmp(ge_init_seen_dev, "") != 0 || strcmp(ge_activate_seen_dev, "") != 0)
        error("GEaddDevice2(NULL) saw '%s' / '%s'", ge_init_seen_dev, ge_activate_seen_dev);

    /* 4. GEaddDevice reads existing .Device, does NOT overwrite it, does NOT call GEinitDisplayList */
    Rf_defineVar(install(".Device"), mkString("preset_direct"), R_BaseEnv);
    int save_before = ge_save_state_count;
    pGEDevDesc gdd4 = make_mock_device(1);
    GEaddDevice(gdd4);
    if (strcmp(ge_init_seen_dev, "preset_direct") != 0 || strcmp(ge_activate_seen_dev, "preset_direct") != 0)
        error("GEaddDevice saw '%s' / '%s'", ge_init_seen_dev, ge_activate_seen_dev);
    if (ge_save_state_count != save_before)
        error("GEaddDevice unexpectedly called GEinitDisplayList");
    int devnum4 = GEdeviceNumber(gdd4);
    if (devnum4 != 4)
        error("expected devnum4 == 4, got %d", devnum4);
    SEXP devs = Rf_findVarInFrame(R_BaseEnv, install(".Devices"));
    SEXP dev4_entry = Rf_elt(devs, 4);
    if (TYPEOF(dev4_entry) != STRSXP || strcmp(CHAR(STRING_ELT(dev4_entry, 0)), "preset_direct") != 0)
        error(".Devices[[5]] did not record preset_direct");

    /* 5. GEdestroyDevDesc: null-safe, calls GE_FinaliseState, does NOT call dev->close or touch device table */
    GEdestroyDevDesc(NULL);
    int num_before = NumDevices();
    int cur_before = curDevice();
    int close_before = ge_close_count;
    int fin_before = ge_finalise_count;

    pGEDevDesc standalone = make_mock_device(0);
    GESystemDesc *sd = (GESystemDesc *) calloc(1, sizeof(GESystemDesc));
    if (sd == NULL) {
        GEdestroyDevDesc(standalone);
        Rf_error("out of memory");
    }
    sd->callback = mock_ge_system_cb;
    sd->systemSpecific = &ge_sys_marker_val;
    standalone->gesd[0] = sd;
    GEdestroyDevDesc(standalone);

    if (ge_finalise_count != fin_before + 1)
        error("GEdestroyDevDesc did not call GE_FinaliseState");
    if (ge_close_count != close_before)
        error("GEdestroyDevDesc must NOT call dev->close");
    if (NumDevices() != num_before || curDevice() != cur_before)
        error("GEdestroyDevDesc mutated device table");

    /* Clean up open mock devices and unregister system */
    GEkillDevice(gdd4);
    GEkillDevice(gdd3);
    GEkillDevice(gdd2);
    GEkillDevice(gdd1);
    GEunregisterSystem(sys_idx);

    if (NumDevices() != 1 || curDevice() != 0)
        error("devices not cleaned up: NumDevices=%d curDevice=%d", NumDevices(), curDevice());
    if (ge_close_count != 4)
        error("expected 4 close calls, got %d", ge_close_count);

    return ScalarLogical(TRUE);
}

SEXP rt_ge_add_null_device(SEXP mode)
{
    int m = asInteger(mode);
    if (m == 0)
        GEaddDevice(NULL);
    else if (m == 1)
        GEaddDevice2(NULL, "null_test");
    else
        GEaddDevice2f(NULL, "null_test", "/tmp/x");
    return R_NilValue;
}

static void call_check_available(void *data)
{
    (void) data;
    R_CheckDeviceAvailable();
}

static void call_add_overflow_device(void *data)
{
    (void) data;
    pGEDevDesc gdd = make_mock_device(1);
    GEaddDevice2(gdd, "slot63_overflow");
}

SEXP rt_ge_slot63_lifecycle_test(void)
{
    ge_close_count = 0;
    if (NumDevices() != 1)
        error("expected clean start with NumDevices == 1, got %d", NumDevices());
    if (!R_CheckDeviceAvailableBool())
        error("expected R_CheckDeviceAvailableBool() == TRUE at start");

    pGEDevDesc devs[62];
    for (int i = 0; i < 62; i++) {
        if (!R_CheckDeviceAvailableBool())
            error("expected available at i=%d (NumDevices=%d)", i, NumDevices());
        R_CheckDeviceAvailable();
        devs[i] = make_mock_device(1);
        char name[32];
        snprintf(name, sizeof(name), "dev_%d", i + 1);
        GEaddDevice2(devs[i], name);
    }

    /* Now 62 real devices + null device => NumDevices == 63 == R_MaxDevices - 1 */
    if (NumDevices() != 63)
        error("expected NumDevices == 63, got %d", NumDevices());
    if (R_CheckDeviceAvailableBool())
        error("expected R_CheckDeviceAvailableBool() == FALSE at 62 real devices (NumDevices == 63)");
    if (R_ToplevelExec(call_check_available, NULL))
        error("expected R_CheckDeviceAvailable() to error at NumDevices == 63");

    /* Skipping R_CheckDeviceAvailable: slot 63 is allocated, then killed (dev->close runs) and errors */
    int close_before = ge_close_count;
    if (R_ToplevelExec(call_add_overflow_device, NULL))
        error("expected GEaddDevice2 into slot 63 to error");
    if (ge_close_count != close_before + 1)
        error("expected slot 63 overflow device's close hook to run (before=%d, after=%d)", close_before, ge_close_count);
    if (NumDevices() != 63)
        error("expected NumDevices restored to 63 after slot 63 overflow, got %d", NumDevices());
    if (curDevice() != 1)
        error("expected curDevice restored to 1 after slot 63 overflow, got %d", curDevice());

    char cur_dev_name[128], cur_dev_fp[128];
    capture_dot_device(cur_dev_name, sizeof(cur_dev_name), cur_dev_fp, sizeof(cur_dev_fp));
    if (strcmp(cur_dev_name, "dev_1") != 0)
        error("expected .Device restored to 'dev_1', got '%s'", cur_dev_name);

    /* Close all 62 devices */
    for (int i = 61; i >= 0; i--) {
        GEkillDevice(devs[i]);
    }
    if (NumDevices() != 1 || !R_CheckDeviceAvailableBool())
        error("expected clean teardown after closing 62 devices");

    return ScalarLogical(TRUE);
}

SEXP rt_ge_glyph_accessors_test(SEXP glyph_info, SEXP glyphs_no_rot, SEXP glyph_font)
{
    SEXP glyphs = R_GE_glyphInfoGlyphs(glyph_info);
    SEXP fonts = R_GE_glyphInfoFonts(glyph_info);
    if (glyphs != VECTOR_ELT(glyph_info, 0))
        error("R_GE_glyphInfoGlyphs mismatch");
    if (fonts != VECTOR_ELT(glyph_info, 1))
        error("R_GE_glyphInfoFonts mismatch");

    if (R_GE_glyphID(glyphs) != VECTOR_ELT(glyphs, 0))
        error("R_GE_glyphID mismatch");
    if (R_GE_glyphX(glyphs) != VECTOR_ELT(glyphs, 1))
        error("R_GE_glyphX mismatch");
    if (R_GE_glyphY(glyphs) != VECTOR_ELT(glyphs, 2))
        error("R_GE_glyphY mismatch");
    if (R_GE_glyphFont(glyphs) != VECTOR_ELT(glyphs, 3))
        error("R_GE_glyphFont mismatch");
    if (R_GE_glyphSize(glyphs) != VECTOR_ELT(glyphs, 4))
        error("R_GE_glyphSize mismatch");
    if (R_GE_glyphColour(glyphs) != VECTOR_ELT(glyphs, 5))
        error("R_GE_glyphColour mismatch");
    if (R_GE_glyphRotation(glyphs) != VECTOR_ELT(glyphs, 6))
        error("R_GE_glyphRotation mismatch");

    if (R_GE_hasGlyphRotation(glyphs) != TRUE)
        error("expected R_GE_hasGlyphRotation(glyphs) == TRUE");
    if (R_GE_hasGlyphRotation(glyphs_no_rot) != FALSE)
        error("expected R_GE_hasGlyphRotation(glyphs_no_rot) == FALSE");

    if (R_GE_glyphFontNumVar(glyph_font) != 2)
        error("expected 2 font vars, got %d", R_GE_glyphFontNumVar(glyph_font));
    if (strcmp(R_GE_glyphFontVarAxis(glyph_font, 0), "wght") != 0)
        error("axis 0 mismatch");
    if (strcmp(R_GE_glyphFontVarAxis(glyph_font, 1), "wdth") != 0)
        error("axis 1 mismatch");
    if (R_GE_glyphFontVarValue(glyph_font, 0) != 700.0)
        error("value 0 mismatch");
    if (R_GE_glyphFontVarValue(glyph_font, 1) != 100.5)
        error("value 1 mismatch");

    return ScalarLogical(TRUE);
}

SEXP rt_ge_glyph_font_var_axis(SEXP glyph_font, SEXP idx)
{
    return mkString(R_GE_glyphFontVarAxis(glyph_font, asInteger(idx)));
}

SEXP rt_ge_glyph_font_var_value(SEXP glyph_font, SEXP idx)
{
    return ScalarReal(R_GE_glyphFontVarValue(glyph_font, asInteger(idx)));
}

SEXP rt_ge_glyph_id_call(SEXP glyphs)
{
    return R_GE_glyphID(glyphs);
}

SEXP rt_ge_glyph_rotation_call(SEXP glyphs)
{
    return R_GE_glyphRotation(glyphs);
}

static void close_check_dev_close(pDevDesc dd)
{
    ge_close_count++;
    if (ge_closing_gdd != NULL) {
        ge_close_saw_num = GEdeviceNumber(ge_closing_gdd);
        ge_close_saw_gdd = GEgetDevice(ge_closing_expected_num);
        /* Reentrant kill of a closing device must be a safe no-op. */
        GEkillDevice(ge_closing_gdd);
        /* Reentrant GEaddDevice2 must NOT reuse the closing slot prematurely. */
        ge_reentrant_gdd = make_mock_device(1);
        GEaddDevice2(ge_reentrant_gdd, "reentrant_in_close");
        ge_reentrant_num = GEdeviceNumber(ge_reentrant_gdd);
    }
    if (dd && dd->deviceSpecific != NULL) {
        free(dd->deviceSpecific);
        dd->deviceSpecific = NULL;
    }
}

SEXP rt_ge_close_slot_reserved_test(void)
{
    int sys_idx = -1;
    GEregisterSystem(mock_ge_system_cb, &sys_idx);
    if (sys_idx < 0 || sys_idx >= MAX_GRAPHICS_SYSTEMS)
        error("bad sys_idx: %d", sys_idx);

    ge_close_count = 0;
    ge_finalise_count = 0;
    ge_closing_gdd = NULL;
    ge_closing_expected_num = 0;
    ge_close_saw_num = -1;
    ge_close_saw_gdd = NULL;
    ge_fin_saw_num = -1;
    ge_fin_saw_gdd = NULL;
    ge_reentrant_gdd = NULL;
    ge_reentrant_num = -1;

    pGEDevDesc gdd1 = make_mock_device(1);
    gdd1->dev->close = close_check_dev_close;
    GEaddDevice2(gdd1, "closing_dev");

    int devnum1 = GEdeviceNumber(gdd1);
    if (devnum1 != 1)
        error("expected devnum1 == 1, got %d", devnum1);

    ge_closing_gdd = gdd1;
    ge_closing_expected_num = devnum1;
    GEkillDevice(gdd1);
    ge_closing_gdd = NULL;

    if (ge_close_count != 1)
        error("expected close_count == 1 (reentrant kill must not double-close), got %d", ge_close_count);
    if (ge_close_saw_num != devnum1)
        error("GEdeviceNumber inside dev->close returned %d, expected %d", ge_close_saw_num, devnum1);
    if (ge_close_saw_gdd != gdd1)
        error("GEgetDevice(%d) inside dev->close did not return gdd1", devnum1);
    if (ge_fin_saw_num != devnum1)
        error("GEdeviceNumber inside GE_FinaliseState returned %d, expected %d", ge_fin_saw_num, devnum1);
    if (ge_fin_saw_gdd != gdd1)
        error("GEgetDevice(%d) inside GE_FinaliseState did not return gdd1", devnum1);
    if (ge_reentrant_num == devnum1 || ge_reentrant_num != 2)
        error("reentrant GEaddDevice2 reused closing slot or wrong slot: got %d, expected 2", ge_reentrant_num);
    if (GEdeviceNumber(gdd1) != 0)
        error("GEdeviceNumber(gdd1) after close returned %d, expected 0", GEdeviceNumber(gdd1));
    if (GEgetDevice(devnum1) != NULL)
        error("GEgetDevice(%d) after close was not NULL", devnum1);
    if (curDevice() != ge_reentrant_num || NumDevices() != 2)
        error("unexpected state after close: curDevice=%d NumDevices=%d", curDevice(), NumDevices());

    GEkillDevice(ge_reentrant_gdd);
    ge_reentrant_gdd = NULL;
    GEunregisterSystem(sys_idx);

    if (NumDevices() != 1 || curDevice() != 0)
        error("expected clean teardown, got NumDevices=%d curDevice=%d", NumDevices(), curDevice());

    return ScalarLogical(TRUE);
}

SEXP rt_ge_has_glyph_rotation_call(SEXP glyphs)
{
    return ScalarLogical(R_GE_hasGlyphRotation(glyphs));
}

SEXP rt_ge_glyph_id_weakref_test(SEXP key, SEXP val)
{
    SEXP wr = PROTECT(R_MakeWeakRef(key, val, R_NilValue, FALSE));
    SEXP got = R_GE_glyphID(wr);
    UNPROTECT(1);
    return got;
}

/* Bypass R's names<- padding to test R_GE_glyphFontVarAxis bounds check on short names. */
SEXP rt_ge_set_raw_short_names(SEXP x, SEXP short_names)
{
    SEXP attr = PROTECT(CONS(short_names, R_NilValue));
    SET_TAG(attr, R_NamesSymbol);
    SET_ATTRIB(x, attr);
    UNPROTECT(1);
    return x;
}

/* (Defn.h's, in no installed header) */
extern void Rf_sortVector(SEXP, Rboolean);
SEXP rt_sort_vector_call(SEXP x, SEXP decreasing)
{
    Rf_sortVector(x, (Rboolean) asLogical(decreasing));
    return x;
}

/* ---- eventloop.c (R_ext/eventloop.h) --------------------------------- */

extern void (*Rg_PolledEvents)(void);
extern int Rg_wait_usec;
extern void R_setStartTime(void);

static int el_handler_calls = 0;
static void *el_handler_last_data = NULL;
static int el_polled_calls = 0;
static int el_g_polled_calls = 0;

static void el_test_handler(void *data)
{
    el_handler_calls++;
    el_handler_last_data = data;
}

static void el_test_polled(void)
{
    el_polled_calls++;
}

static void el_test_g_polled(void)
{
    el_g_polled_calls++;
}

SEXP rt_eventloop_roundtrip_test(void)
{
    if (R_InputHandlers == NULL)
        error("R_InputHandlers is NULL");

    /* Check data symbols resolve and are writable. */
    int old_wait = R_wait_usec;
    int old_gwait = Rg_wait_usec;
    R_wait_usec = 1234;
    Rg_wait_usec = 5678;
    if (R_wait_usec != 1234 || Rg_wait_usec != 5678)
        error("wait_usec globals not writable");
    R_wait_usec = old_wait;
    Rg_wait_usec = old_gwait;

    /* R_setStartTime should be callable cleanly. */
    R_setStartTime();

    /* removeInputHandler(NULL) returns 0. */
    if (removeInputHandler(&R_InputHandlers, NULL) != 0)
        error("removeInputHandler(NULL) returned non-zero");

    /* Pipe-backed add/get/checkActivity/getSelectedHandler/runHandlers/remove round-trip. */
    int fds[2];
    if (pipe(fds) != 0)
        error("pipe() failed");

    el_handler_calls = 0;
    el_handler_last_data = NULL;
    int sentinel = 0x1234;

    InputHandler *h = addInputHandler(R_InputHandlers, fds[0], el_test_handler, 77);
    if (h == NULL) {
        close(fds[0]);
        close(fds[1]);
        error("addInputHandler returned NULL");
    }
    h->userData = &sentinel;

    if (getInputHandler(R_InputHandlers, fds[0]) != h) {
        removeInputHandler(&R_InputHandlers, h);
        close(fds[0]);
        close(fds[1]);
        error("getInputHandler did not find registered handler");
    }

    char byte = 'x';
    if (write(fds[1], &byte, 1) != 1) {
        removeInputHandler(&R_InputHandlers, h);
        close(fds[0]);
        close(fds[1]);
        error("write() to pipe failed");
    }

    fd_set *mask = R_checkActivity(100000, 1);
    if (mask == NULL) {
        removeInputHandler(&R_InputHandlers, h);
        close(fds[0]);
        close(fds[1]);
        error("R_checkActivity returned NULL for readable pipe");
    }

    InputHandler *sel = getSelectedHandler(R_InputHandlers, mask);
    if (sel != h) {
        removeInputHandler(&R_InputHandlers, h);
        close(fds[0]);
        close(fds[1]);
        error("getSelectedHandler returned unexpected handler");
    }

    R_runHandlers(R_InputHandlers, mask);
    if (el_handler_calls != 1 || el_handler_last_data != &sentinel) {
        removeInputHandler(&R_InputHandlers, h);
        close(fds[0]);
        close(fds[1]);
        error("R_runHandlers did not invoke handler with userData (calls=%d)", el_handler_calls);
    }

    /* R_runHandlers(..., NULL) invokes Rg_PolledEvents and R_PolledEvents. */
    void (*old_polled)(void) = R_PolledEvents;
    void (*old_gpolled)(void) = Rg_PolledEvents;
    el_polled_calls = 0;
    el_g_polled_calls = 0;
    R_PolledEvents = el_test_polled;
    Rg_PolledEvents = el_test_g_polled;
    R_runHandlers(R_InputHandlers, NULL);
    R_PolledEvents = old_polled;
    Rg_PolledEvents = old_gpolled;
    if (el_polled_calls != 1 || el_g_polled_calls != 1) {
        removeInputHandler(&R_InputHandlers, h);
        close(fds[0]);
        close(fds[1]);
        error("R_runHandlers(NULL) did not invoke polled events (R=%d, Rg=%d)",
              el_polled_calls, el_g_polled_calls);
    }

    if (removeInputHandler(&R_InputHandlers, h) != 1) {
        close(fds[0]);
        close(fds[1]);
        error("removeInputHandler did not return 1");
    }
    if (getInputHandler(R_InputHandlers, fds[0]) != NULL) {
        close(fds[0]);
        close(fds[1]);
        error("getInputHandler still found removed handler");
    }

    /* R_SelectEx accepts n == FD_SETSIZE (maxfd + 1); zero timeout with NULL sets. */
    struct timeval tv0 = {0, 0};
    if (R_SelectEx(FD_SETSIZE, NULL, NULL, NULL, &tv0, NULL) < 0)
        error("R_SelectEx(FD_SETSIZE, ...) failed unexpectedly");

    /* Negative fd handler is skipped safely (no FD_SET/FD_CLR/FD_ISSET UB). */
    InputHandler *neg = addInputHandler(R_InputHandlers, -1, el_test_handler, XActivity);
    if (neg == NULL)
        error("addInputHandler(-1) returned NULL");
    (void)R_checkActivity(0, 1);
    fd_set empty;
    FD_ZERO(&empty);
    R_runHandlers(R_InputHandlers, &empty);
    if (getSelectedHandler(R_InputHandlers, &empty) != NULL)
        error("getSelectedHandler matched empty mask");
    if (removeInputHandler(&R_InputHandlers, neg) != 1)
        error("removeInputHandler(neg) did not return 1");

    /* removeInputHandler must not free static BasicInputHandler. */
    InputHandler *saved_head = R_InputHandlers;
    InputHandler *saved_next = saved_head ? saved_head->next : NULL;
    InputHandler *dummy_head = saved_head;
    if (dummy_head != NULL && removeInputHandler(&dummy_head, saved_head) == 1) {
        saved_head->next = saved_next;
        R_InputHandlers = saved_head;
    }

    close(fds[0]);
    close(fds[1]);
    return ScalarLogical(TRUE);
}

SEXP rt_eventloop_add_bad_fd(SEXP fd_sxp)
{
    int fd = asInteger(fd_sxp);
    addInputHandler(R_InputHandlers, fd, el_test_handler, 1);
    return R_NilValue;
}

SEXP rt_eventloop_select_bad_n(SEXP n_sxp)
{
    int n = asInteger(n_sxp);
    R_SelectEx(n, NULL, NULL, NULL, NULL, NULL);
    return R_NilValue;
}

SEXP rt_eventloop_fd_setsize(void)
{
    return ScalarInteger(FD_SETSIZE);
}
