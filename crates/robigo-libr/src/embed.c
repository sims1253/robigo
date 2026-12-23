/* robigo-libr's C half: what GNU R's unix/system.c, unix/sys-std.c and
 * unix/Rembedded.c define for an application that embeds R (Rembedded.h,
 * Rinterface.h): the process globals an embedding application sets before
 * setup_Rmainloop (R_Interactive, R_NoEcho, R_SignalHandlers,
 * R_Outputfile, R_Consolefile, the ptr_R_* callbacks), the
 * functions that dispatch through them, the console the runtime writes
 * through them (robigo_libr_console_*), and the SEXP globals of GNU R's
 * Rinternals.h as data, for applications built against GNU R's headers
 * (rpy2's ABI mode reads R_GlobalEnv with dlsym). Only in libR.so: the
 * robigo executable exports none of this (docs/distribution.md, Run R).
 *
 * The per-isolate C globals stay robigo's (robigo_capi.h): the data copies
 * below are the one embedded session's, set when setup_Rmainloop has
 * started it (robigo_libr_fill_globals), and never change after (the
 * objects never move: robigo_capi.h). Package code built against robigo's
 * headers reads the isolate's block through its macros instead. */

#include <limits.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#ifndef _WIN32
#include <unistd.h>
#endif

#include "robigo_capi.h"

typedef int Rboolean; /* R_ext/Boolean.h's enum, an int */
typedef int SA_TYPE;  /* R_ext/RStartup.h's enum, an int */

/* ---- Rinterface.h's data (GNU R's initial values: Defn.h, main.c) ---- */

Rboolean R_Interactive = 1;
Rboolean R_NoEcho = 0;
FILE *R_Consolefile = NULL;
FILE *R_Outputfile = NULL;
int R_running_as_main_program = 0;
/* R_CStackLimit, R_CStackStart and R_CStackDir are robigo-rtcore's
 * process words (limits.rs), the executable's too: the isolate that holds
 * them keeps them current, and Rf_initialize_R sets them as GNU R's does */
int R_SignalHandlers = 1;
/* Rembedded.h's and Rinterface.h's paths, set by Rf_initialize_R
 * (R_Home) and setup_Rmainloop (R_TempDir) */
char *R_Home = NULL;
char *R_TempDir = NULL;
int R_DirtyImage = 0;
static char gui_unknown[] = "unknown";
char *R_GUIType = gui_unknown;
char *R_HistoryFile = NULL;
int R_HistorySize = 512;
int R_RestoreHistory = 1;
SA_TYPE SaveAction = 5;    /* SA_SAVEASK */
SA_TYPE RestoreAction = 1; /* SA_RESTORE */
static int robigo_libr_quiet = 0;

/* the callbacks (Rinterface.h with R_INTERFACE_PTRS); ptr_R_loadhistory,
 * ptr_R_savehistory, ptr_R_addhistory and the ptr_do_* ones are
 * robigo-rtapi's (api.c), in the executable too */
void (*ptr_R_Suicide)(const char *);
void (*ptr_R_ShowMessage)(const char *);
int (*ptr_R_ReadConsole)(const char *, unsigned char *, int, int);
void (*ptr_R_WriteConsole)(const char *, int);
void (*ptr_R_WriteConsoleEx)(const char *, int, int);
void (*ptr_R_ResetConsole)(void);
void (*ptr_R_FlushConsole)(void);
void (*ptr_R_ClearerrConsole)(void);
void (*ptr_R_Busy)(int);
void (*ptr_R_CleanUp)(SA_TYPE, int, int);
int (*ptr_R_ShowFiles)(int, const char **, const char **, const char *, Rboolean, const char *);
int (*ptr_R_ChooseFile)(int, char *, int);
int (*ptr_R_EditFile)(const char *);
int (*ptr_R_EditFiles)(int, const char **, const char **, const char *);
void (*ptr_R_ProcessEvents)(void);
int (*R_timeout_handler)(void);
long R_timeout_val;

/* ---- Rinternals.h's SEXP globals, as data (see the file's comment) ---- */

SEXP R_GlobalEnv;
SEXP R_EmptyEnv;
SEXP R_BaseEnv;
SEXP R_BaseNamespace;
SEXP R_NamespaceRegistry;
SEXP R_UnboundValue;
SEXP R_MissingArg;
SEXP R_NaString;
SEXP R_BlankString;
SEXP R_BlankScalarString;
SEXP R_Srcref;
#define ROBIGO_LIBR_DEFINE(name, str) SEXP name;
ROBIGO_CAPI_SYMBOLS(ROBIGO_LIBR_DEFINE)
#undef ROBIGO_LIBR_DEFINE

/* The data copies of the session's block g, once its start is over. */
void robigo_libr_fill_globals(const struct robigo_cglobals *g)
{
    R_GlobalEnv = g->R_GlobalEnv;
    R_EmptyEnv = g->R_EmptyEnv;
    R_BaseEnv = g->R_BaseEnv;
    R_BaseNamespace = g->R_BaseNamespace;
    R_NamespaceRegistry = g->R_NamespaceRegistry;
    R_UnboundValue = g->R_UnboundValue;
    R_MissingArg = g->R_MissingArg;
    R_NaString = g->R_NaString;
    R_BlankString = g->R_BlankString;
    R_BlankScalarString = g->R_BlankScalarString;
    R_Srcref = g->R_NilValue;
#define ROBIGO_LIBR_FILL(name, str) name = g->name;
    ROBIGO_CAPI_SYMBOLS(ROBIGO_LIBR_FILL)
#undef ROBIGO_LIBR_FILL
}

/* ---- the console the runtime writes through (robigo-libr's lib.rs) ---- */

/* R_WriteConsoleEx(buf, len, otype) of len bytes that need not end in a
 * NUL: the callbacks are given a NUL-terminated copy, as GNU R's are. */
static void write_console_ex(const char *buf, size_t len, int otype)
{
    char small[1024];
    char *p = len < sizeof small ? small : malloc(len + 1);
    if (p == NULL)
        return; /* (GNU R's vasprintf failing: nothing written) */
    memcpy(p, buf, len);
    p[len] = '\0';
    /* the callbacks' length is an int (GNU R's writes are vsnprintf's int
     * results): a longer write goes in pieces of at most INT_MAX bytes,
     * each NUL-terminated in the copy; an empty one is still written */
    size_t off = 0;
    do {
        size_t n = len - off > (size_t)INT_MAX ? (size_t)INT_MAX : len - off;
        char after = p[off + n];
        p[off + n] = '\0';
        if (ptr_R_WriteConsole)
            ptr_R_WriteConsole(p + off, (int)n);
        else if (ptr_R_WriteConsoleEx)
            ptr_R_WriteConsoleEx(p + off, (int)n, otype);
        p[off + n] = after;
        off += n;
    } while (off < len);
    if (p != small)
        free(p);
}

/* Rprintf's end (stdout_vfprintf): R_Outputfile, else the console's
 * callback with otype 0 (Rcons_vprintf).
 * R: printutils.c:stdout_vfprintf, Rcons_vprintf */
void robigo_libr_console_out(const char *buf, size_t len)
{
    if (R_Outputfile) {
        fwrite(buf, 1, len, R_Outputfile);
        /* R: printutils.c:Rvprintf_internal flushes the connection after
         * each write, so the application's own writes keep their order */
        fflush(R_Outputfile);
    } else
        write_console_ex(buf, len, 0);
}

/* REprintf's end: R_Consolefile, after R_Outputfile is flushed when they
 * differ, else the console's callback with otype 1. (The runtime's
 * console flushes its output first, which is robigo_libr_console_flush.)
 * R: printutils.c:REvprintf */
void robigo_libr_console_err(const char *buf, size_t len)
{
    if (R_Consolefile) {
        fwrite(buf, 1, len, R_Consolefile);
        fflush(R_Consolefile);
    } else
        write_console_ex(buf, len, 1);
}

void robigo_libr_console_flush(void)
{
    if (R_Outputfile)
        fflush(R_Outputfile);
}

/* ---- GNU R's standard callbacks (Rf_initialize_R's defaults) ---- */

/* robigo-rtapi's (api.c) */
extern void REprintf(const char *, ...);

/* Rust internal callbacks registered by Rf_initialize_R (no exported
 * `robigo_libr_*` symbols in the cdylib dynamic symbol table). */
struct robigo_libr_rust_hooks {
    void (*set_params)(int quiet, int site_file, int init_file, int restore, int save,
                       size_t vsize, size_t nsize, size_t max_vsize, size_t max_nsize, size_t ppsize);
    void (*sync_save_action)(int save);
    void (*print_version)(void);
    void (*suicide)(const char *s);
    void (*clean_up)(SA_TYPE saveact, int status, int runLast);
};
static struct robigo_libr_rust_hooks rust_hooks;

void robigo_libr_set_rust_hooks(const struct robigo_libr_rust_hooks *h)
{
    rust_hooks = *h;
}

static void robigo_libr_keep_exports(void);

/* R: unix/sys-std.c:Rstd_Suicide. Before the session exists (Rf_initialize_R's
 * checks) nothing is cleaned up: the message, and status 2. */
static void Rstd_Suicide(const char *s)
{
    if (robigo_cg == NULL || robigo_cg->isolate == NULL || rust_hooks.suicide == NULL) {
        static const char head[] = "Fatal error: ";
        robigo_libr_console_err(head, sizeof head - 1);
        robigo_libr_console_err(s, strlen(s));
        robigo_libr_console_err("\n", 1);
        exit(2);
    }
    rust_hooks.suicide(s);
}

/* REprintf("%s\n", s). Before the session exists, REprintf's console end
 * alone, as GNU R's REprintf reaches it then (to stdout this early: no
 * R_Consolefile yet).
 * R: unix/sys-std.c:Rstd_ShowMessage */
static void Rstd_ShowMessage(const char *s)
{
    if (robigo_cg == NULL || robigo_cg->isolate == NULL) {
        size_t n = strlen(s);
        char *p = malloc(n + 2);
        if (p == NULL)
            return;
        memcpy(p, s, n);
        p[n] = '\n';
        p[n + 1] = '\0';
        robigo_libr_console_err(p, n + 1);
        free(p);
        return;
    }
    REprintf("%s\n", s);
}

/* R: unix/sys-std.c:Rstd_WriteConsole */
static void Rstd_WriteConsole(const char *buf, int len)
{
    (void)len;
    printf("%s", buf);
    fflush(stdout);
}

static void Rstd_ResetConsole(void) {}
static void Rstd_FlushConsole(void) {}
static void Rstd_ClearerrConsole(void) { clearerr(stdin); }
static void Rstd_Busy(int which) { (void)which; }

/* robigo-rtapi's console reader (sysutils.rs), robigo's Rstd_ReadConsole */
extern int R_ReadConsole(const char *, unsigned char *, int, int);

/* Rf_initialize_R's ptr_R_* defaults. ptr_R_ShowFiles, ptr_R_ChooseFile,
 * ptr_R_EditFile and ptr_R_ProcessEvents stay NULL: robigo's file.show,
 * file.choose and edit do not go through them.
 * R: unix/system.c:Rf_initialize_R */
void robigo_libr_std_callbacks(void)
{
    robigo_libr_keep_exports();
    ptr_R_Suicide = Rstd_Suicide;
    ptr_R_ShowMessage = Rstd_ShowMessage;
    ptr_R_ReadConsole = R_ReadConsole;
    ptr_R_WriteConsole = Rstd_WriteConsole;
    ptr_R_ResetConsole = Rstd_ResetConsole;
    ptr_R_FlushConsole = Rstd_FlushConsole;
    ptr_R_ClearerrConsole = Rstd_ClearerrConsole;
    ptr_R_Busy = Rstd_Busy;
    ptr_R_CleanUp = rust_hooks.clean_up;
    ptr_R_EditFile = NULL;
    R_timeout_handler = NULL;
    R_timeout_val = 0;
}

/* The end of Rf_initialize_R: on Unix the console is a file.
 * R: unix/system.c:Rf_initialize_R */
void robigo_libr_std_files(void)
{
    R_Outputfile = stdout;
    R_Consolefile = stderr;
}

void robigo_libr_show_message(const char *s)
{
    if (ptr_R_ShowMessage)
        ptr_R_ShowMessage(s);
    else
        Rstd_ShowMessage(s);
}

/* ---- the front end the runtime calls (robigo_rtcore::FrontEnd) ---- */

/* Where GNU R's evaluator, error handling and console call R_ShowMessage,
 * R_ResetConsole, R_FlushConsole, R_ClearerrConsole, R_Busy,
 * R_ProcessEvents, R_CleanUp and R_ReadConsole, robigo's runtime calls
 * these (lib.rs installs them): each reads the application's pointer at
 * the call, as unix/system.c's dispatchers do. (A NULL pointer, which GNU
 * R would call, is skipped.) Each takes one data word and returns one
 * (robigo_rtcore::HostFn), so the runtime calls it straight from a bounded
 * host transition's trampoline (Cx::transition_host): no Rust frame lies
 * between the transition and the application's code, which may call back
 * into R or raise an R error that lands at the transition. */
uintptr_t robigo_libr_fe_show_message(void *s)
{
    if (ptr_R_ShowMessage) ptr_R_ShowMessage((const char *)s);
    return 0;
}
uintptr_t robigo_libr_fe_reset_console(void *unused)
{
    (void)unused;
    if (ptr_R_ResetConsole) ptr_R_ResetConsole();
    return 0;
}
uintptr_t robigo_libr_fe_flush_console(void *unused)
{
    (void)unused;
    if (ptr_R_FlushConsole) ptr_R_FlushConsole();
    return 0;
}
uintptr_t robigo_libr_fe_clearerr_console(void *unused)
{
    (void)unused;
    if (ptr_R_ClearerrConsole) ptr_R_ClearerrConsole();
    return 0;
}
uintptr_t robigo_libr_fe_busy(void *which)
{
    if (ptr_R_Busy) ptr_R_Busy((int)(intptr_t)which);
    return 0;
}

/* R: unix/sys-unix.c:R_ProcessEvents (its time limits are the runtime's) */
static void nop(void);
extern void (*R_PolledEvents)(void);
int robigo_libr_fe_has_process_events(void)
{
    return ptr_R_ProcessEvents != NULL || (R_PolledEvents != NULL && R_PolledEvents != nop);
}
uintptr_t robigo_libr_fe_process_events(void *unused)
{
    (void)unused;
    if (ptr_R_ProcessEvents) ptr_R_ProcessEvents();
    if (R_PolledEvents) R_PolledEvents();
    return 0;
}

/* R_CleanUp when the application replaced ptr_R_CleanUp (which does not
 * return); with Rf_initialize_R's default the runtime's own clean-up runs
 * (robigo_libr_clean_up is that default, so it is not entered twice).
 * The data is robigo_rtcore::CleanUpArgs. */
__attribute__((noreturn)) void R_CleanUp(SA_TYPE saveact, int status, int runLast);
struct robigo_libr_clean_up_args {
    int saveact, status, run_last;
};
uintptr_t robigo_libr_fe_clean_up(void *data)
{
    const struct robigo_libr_clean_up_args *a = data;
    if (ptr_R_CleanUp != rust_hooks.clean_up)
        R_CleanUp(a->saveact, a->status, a->run_last);
    return 0;
}

/* R_ReadConsole through the application's ptr_R_ReadConsole: used is 0
 * when it is Rf_initialize_R's default (robigo's reader, R_ReadConsole
 * itself). The data is robigo_rtcore::ReadConsoleArgs. */
struct robigo_libr_read_console_args {
    const char *prompt;
    unsigned char *buf;
    int len, hist, used, n;
};
uintptr_t robigo_libr_fe_read_console(void *data)
{
    struct robigo_libr_read_console_args *a = data;
    a->used = ptr_R_ReadConsole != R_ReadConsole;
    if (a->used)
        a->n = ptr_R_ReadConsole(a->prompt, a->buf, a->len, a->hist);
    return 0;
}

/* What robigo's console reader (Rstd_ReadConsole's port) would bypass, by
 * name, or NULL: interactive, the event loop Rstd_ReadConsole runs while it
 * waits (input handlers beyond stdin's, R_PolledEvents with R_wait_usec or
 * Rg_wait_usec). ptr_R_ReadConsole itself is honoured directly by the REPL. */
int robigo_libr_input_handlers_beyond_stdin(void);
extern int R_wait_usec, Rg_wait_usec;
const char *robigo_libr_fe_reader_bypass(void)
{
    if (R_Interactive) {
        if (robigo_libr_input_handlers_beyond_stdin())
            return "R_InputHandlers";
        if (R_wait_usec > 0 || Rg_wait_usec > 0)
            return "R_wait_usec";
    }
    return NULL;
}

/* The callbacks robigo does not call yet, when the application set them:
 * 0 is file.show's ptr_R_ShowFiles (Rf_initialize_R's default is
 * Rstd_ShowFiles, which robigo's file.show ports: robigo leaves the
 * pointer NULL for it), 1 edit's ptr_R_EditFile. */
const char *robigo_libr_fe_unhonoured(int which)
{
    switch (which) {
    case 0: return ptr_R_ShowFiles ? "ptr_R_ShowFiles" : NULL;
    case 1: return ptr_R_EditFile ? "ptr_R_EditFile" : NULL;
    default: return NULL;
    }
}

/* ---- Rinterface.h's and Rembedded.h's dispatchers ---- */

/* R: unix/system.c */
__attribute__((noreturn)) void R_Suicide(const char *s)
{
    ptr_R_Suicide(s);
    /* This should not have returned, but belt-and-braces */
    exit(2); /* same status as Rstd_Suicide */
}

/* R: unix/system.c */
void R_WriteConsole(const char *buf, int len)
{
    if (ptr_R_WriteConsole)
        ptr_R_WriteConsole(buf, len);
    else
        ptr_R_WriteConsoleEx(buf, len, 0);
}

/* R: unix/system.c */
void R_WriteConsoleEx(const char *buf, int len, int otype)
{
    if (ptr_R_WriteConsole)
        ptr_R_WriteConsole(buf, len);
    else
        ptr_R_WriteConsoleEx(buf, len, otype);
}

/* R: unix/system.c */
void R_ResetConsole(void) { ptr_R_ResetConsole(); }

/* R: unix/system.c */
__attribute__((noreturn)) void R_CleanUp(SA_TYPE saveact, int status, int runLast)
{
    ptr_R_CleanUp(saveact, status, runLast);
    /* This should not have returned, but belt-and-braces */
    exit(status);
}

/* R: main/sysutils.c */
char *R_HomeDir(void) { return getenv("R_HOME"); }

/* fpu_setup(start): nothing on x86-64 Linux with GCC or Clang (GNU R's
 * code is for FreeBSD, the Intel compiler and NEED___SETFPUCW).
 * R: unix/sys-std.c:fpu_setup */
void fpu_setup(Rboolean start) { (void)start; }

/* Rf_CleanEd() (Defn.h's CleanEd): GNU R removes the temporary file
 * edit() wrote; robigo's edit() is not implemented, so there is none.
 * R: main/edit.c:CleanEd */
void Rf_CleanEd(void) {}

int Rf_initialize_R(int ac, char **av);
void setup_Rmainloop(void);
void run_Rmainloop(void);

/* R: unix/Rembedded.c */
int Rf_initEmbeddedR(int argc, char **argv)
{
    Rf_initialize_R(argc, argv);
    R_Interactive = 1; /* Rf_initialize_R set this based on isatty */
    setup_Rmainloop();
    return (1);
}

/* R: main/main.c */
void Rf_mainloop(void)
{
    setup_Rmainloop();
    run_Rmainloop();
}

/* ---- R_ext/RStartup.h's Rstart (Unix: no Win32 fields) ---- */

/* The layout of GNU R 4.6.2's structRstart without Win32's fields,
 * declared as RStartup.h declares it (bit-fields included), so an
 * application built against GNU R's headers shares it. */
typedef struct {
    int R_Quiet;
    int R_NoEcho;
    int R_Interactive;
    int R_Verbose;
    int LoadSiteFile;
    int LoadInitFile;
    int DebugInitFile; /* unused */
    SA_TYPE RestoreAction;
    SA_TYPE SaveAction;
    size_t vsize;
    size_t nsize;
    size_t max_vsize;
    size_t max_nsize;
    size_t ppsize;
    int NoRenviron : 16;
    int RstartVersion : 16;
    int nconnections;
} structRstart;
typedef structRstart *Rstart;

/* Defn.h's R_VSIZE, R_NSIZE, R_PPSSIZE; startup.c's bounds; RStartup.h's SA_TYPE values */
#define ROBIGO_R_VSIZE 67108864UL
#define ROBIGO_R_NSIZE 350000UL
#define ROBIGO_R_PPSSIZE 50000UL
#define ROBIGO_MIN_VSIZE 262144UL
#define ROBIGO_MAX_VSIZE SIZE_MAX
#define ROBIGO_MIN_NSIZE 50000UL
#define ROBIGO_MAX_NSIZE 50000000UL
#define ROBIGO_MEGA 1048576.0
#define ROBIGO_GIGA 1073741824.0
#define ROBIGO_SA_NORESTORE 0
#define ROBIGO_SA_RESTORE 1
#define ROBIGO_SA_DEFAULT 2
#define ROBIGO_SA_NOSAVE 3
#define ROBIGO_SA_SAVE 4
#define ROBIGO_SA_SAVEASK 5

/* lib.rs exports called by embed.c */
void R_SaveGlobalEnvToFile(const char *name);
void R_RestoreGlobalEnvFromFile(const char *name, Rboolean quiet);

/* Current startup heap sizes (R: main/memory.c:R_VSize, R_NSize, R_MaxVSize, R_MaxNSize, R_PPStackSize) */
static size_t robigo_r_vsize = ROBIGO_R_VSIZE;
static size_t robigo_r_nsize = ROBIGO_R_NSIZE;
static size_t robigo_r_max_vsize = SIZE_MAX;
static size_t robigo_r_max_nsize = SIZE_MAX;
static size_t robigo_r_ppsize = ROBIGO_R_PPSSIZE;

/* R: main/printutils.c:R_Decode2Long */
static size_t robigo_decode2long(char *p, int *ierr)
{
    size_t v = (size_t)strtol(p, &p, 10);
    *ierr = 0;
    if (p[0] == '\0') return v;
    if (p[0] == 'G') {
        if ((ROBIGO_GIGA * (double)v) > (double)SIZE_MAX) { *ierr = 4; return v; }
        return (size_t)ROBIGO_GIGA * v;
    } else if (p[0] == 'M') {
        if ((ROBIGO_MEGA * (double)v) > (double)SIZE_MAX) { *ierr = 1; return v; }
        return (size_t)ROBIGO_MEGA * v;
    } else if (p[0] == 'K') {
        if ((1024.0 * (double)v) > (double)SIZE_MAX) { *ierr = 2; return v; }
        return 1024UL * v;
    } else if (p[0] == 'k') {
        if ((1000.0 * (double)v) > (double)SIZE_MAX) { *ierr = 3; return v; }
        return 1000UL * v;
    } else {
        *ierr = -1;
        return v;
    }
}

/* R: main/startup.c:R_SizeFromEnv */
void R_SizeFromEnv(Rstart Rp)
{
    int ierr;
    size_t value;
    char *p, msg[256];

    if ((p = getenv("R_MAX_VSIZE"))) {
        value = robigo_decode2long(p, &ierr);
        if (ierr != 0 || value > ROBIGO_MAX_VSIZE)
            robigo_libr_show_message("WARNING: invalid R_MAX_VSIZE ignored\n");
        else if (value < ROBIGO_MIN_VSIZE) {
            snprintf(msg, sizeof msg,
                     "WARNING: R_MAX_VSIZE smaller than Min_Vsize = %lu is ignored\n",
                     (unsigned long)ROBIGO_MIN_VSIZE);
            robigo_libr_show_message(msg);
        } else
            Rp->max_vsize = value;
    }
    if ((p = getenv("R_VSIZE"))) {
        value = robigo_decode2long(p, &ierr);
        if (ierr != 0 || value > ROBIGO_MAX_VSIZE)
            robigo_libr_show_message("WARNING: invalid R_VSIZE ignored\n");
        else if (value < ROBIGO_MIN_VSIZE) {
            snprintf(msg, sizeof msg,
                     "WARNING: R_VSIZE smaller than Min_Vsize = %lu is ignored\n",
                     (unsigned long)ROBIGO_MIN_VSIZE);
            robigo_libr_show_message(msg);
        } else
            Rp->vsize = value;
    }
    if ((p = getenv("R_NSIZE"))) {
        value = robigo_decode2long(p, &ierr);
        if (ierr != 0 || value > ROBIGO_MAX_NSIZE)
            robigo_libr_show_message("WARNING: invalid R_NSIZE ignored\n");
        else if (value < ROBIGO_MIN_NSIZE) {
            snprintf(msg, sizeof msg,
                     "WARNING: R_NSIZE smaller than Min_Nsize = %lu is ignored\n",
                     (unsigned long)ROBIGO_MIN_NSIZE);
            robigo_libr_show_message(msg);
        } else
            Rp->nsize = value;
    }
}

/* R: main/startup.c:R_DefParamsEx */
int R_DefParamsEx(Rstart Rp, int RstartVersion)
{
    Rp->RstartVersion = RstartVersion;
    if (RstartVersion < 0) return -1;
    if (RstartVersion > 1) return 1;

    Rp->R_Quiet = 0;
    Rp->R_NoEcho = 0;
    Rp->R_Interactive = 1;
    Rp->R_Verbose = 0;
    Rp->RestoreAction = ROBIGO_SA_RESTORE;
    Rp->SaveAction = ROBIGO_SA_SAVEASK;
    Rp->LoadSiteFile = 1;
    Rp->LoadInitFile = 1;
    Rp->DebugInitFile = 0;
    Rp->vsize = ROBIGO_R_VSIZE;
    Rp->nsize = ROBIGO_R_NSIZE;
    Rp->max_vsize = SIZE_MAX;
    Rp->max_nsize = SIZE_MAX;
    Rp->ppsize = ROBIGO_R_PPSSIZE;
    Rp->nconnections = 128;
    Rp->NoRenviron = 0;
    R_SizeFromEnv(Rp);
    return 0;
}

/* R: main/startup.c:R_DefParams */
void R_DefParams(Rstart Rp)
{
    R_DefParamsEx(Rp, 0); /* version 0 for now supported */
}

/* R: main/startup.c:SetSize */
static void set_size(size_t vsize, size_t nsize)
{
    char msg[1024];
    int sml;
    if (vsize < 1000 && vsize > 0) {
        robigo_libr_show_message("WARNING: vsize ridiculously low, Megabytes assumed\n");
        vsize *= (size_t)ROBIGO_MEGA;
    }
    if ((sml = (vsize < ROBIGO_MIN_VSIZE)) || vsize > ROBIGO_MAX_VSIZE) {
        snprintf(msg, sizeof msg,
                 "WARNING: %s v(ector heap)size '%lu' ignored, using default = %gM\n",
                 sml ? "too small" : "too large",
                 (unsigned long)vsize, ROBIGO_R_VSIZE / ROBIGO_MEGA);
        robigo_libr_show_message(msg);
        robigo_r_vsize = ROBIGO_R_VSIZE;
    } else
        robigo_r_vsize = vsize;
    if ((sml = (nsize < ROBIGO_MIN_NSIZE)) || nsize > ROBIGO_MAX_NSIZE) {
        snprintf(msg, sizeof msg,
                 "WARNING: %s language heap (n)size '%lu' ignored, using default = %ld\n",
                 sml ? "too small" : "too large", (unsigned long)nsize, (long)ROBIGO_R_NSIZE);
        robigo_libr_show_message(msg);
        robigo_r_nsize = ROBIGO_R_NSIZE;
    } else
        robigo_r_nsize = nsize;
}

/* R: main/startup.c:SetMaxSize */
static void set_max_size(size_t max_vsize, size_t max_nsize)
{
    char msg[1024];
    if (max_vsize == SIZE_MAX) {
        robigo_r_max_vsize = SIZE_MAX;
    } else if (max_vsize >= robigo_r_vsize) {
        robigo_r_max_vsize = max_vsize;
    } else {
        snprintf(msg, sizeof msg,
                 "WARNING: too small maximum for v(ector heap)size '%lu' ignored,"
                 " the current usage %gM is already larger\n",
                 (unsigned long)max_vsize, robigo_r_vsize / ROBIGO_MEGA);
        robigo_libr_show_message(msg);
    }
    if (max_nsize == SIZE_MAX || max_nsize >= robigo_r_nsize) {
        robigo_r_max_nsize = max_nsize;
    } else {
        snprintf(msg, sizeof msg,
                 "WARNING: too small maximum for language heap (n)size '%lu' ignored,"
                 " the current usage '%lu' is already larger\n",
                 (unsigned long)max_nsize, (unsigned long)robigo_r_nsize);
        robigo_libr_show_message(msg);
    }
}

/* checkBool: robigo refuses a value that is neither 0 nor 1, which GNU R
 * takes as true with a warning from before the session's start. */
static int check_bool(int in, const char *name)
{
    if (in != 0 && in != 1) {
        char msg[256];
        snprintf(msg, sizeof msg,
                 "robigo: R_SetParams with Rp->%s = %d (neither 0 nor 1) is not implemented yet", name, in);
        R_Suicide(msg);
    }
    return in;
}

/* R_SetParams(Rp): the settings for setup_Rmainloop, including heap and
 * protect-stack sizes (vsize, nsize, max_vsize, max_nsize, ppsize).
 * R: main/startup.c:R_SetParams, main/connections.c:R_SetNconn */
void R_SetParams(Rstart Rp)
{
    int quiet = check_bool(Rp->R_Quiet, "R_Quiet");
    R_NoEcho = check_bool(Rp->R_NoEcho, "R_NoEcho");
    R_Interactive = check_bool(Rp->R_Interactive, "R_Interactive");
    if (check_bool(Rp->R_Verbose, "R_Verbose"))
        R_Suicide("robigo: R_SetParams with R_Verbose is not implemented yet");
    int site = check_bool(Rp->LoadSiteFile, "R_LoadSitefile");
    int init = check_bool(Rp->LoadInitFile, "R_LoadInitFile");
    if (Rp->nconnections > 128)
        R_Suicide("robigo: R_SetParams with nconnections > 128 is not implemented yet");
    robigo_libr_quiet = quiet;
    RestoreAction = Rp->RestoreAction;
    SaveAction = Rp->SaveAction;
    set_size(Rp->vsize, Rp->nsize);
    set_max_size(Rp->max_vsize, Rp->max_nsize);
    robigo_r_ppsize = Rp->ppsize > 0 ? Rp->ppsize : ROBIGO_R_PPSSIZE;
    if (rust_hooks.set_params == NULL) {
        static const char msg[] =
            "robigo: R_SetParams other than between Rf_initialize_R and setup_Rmainloop is not implemented yet";
        if (ptr_R_Suicide == NULL) {
            static const char msg_nl[] =
                "robigo: R_SetParams other than between Rf_initialize_R and setup_Rmainloop is not implemented yet\n";
            robigo_libr_console_err(msg_nl, sizeof msg_nl - 1);
            exit(2);
        }
        R_Suicide(msg);
    }
    rust_hooks.set_params(quiet, site, init, Rp->RestoreAction, Rp->SaveAction,
                          robigo_r_vsize, robigo_r_nsize, robigo_r_max_vsize, robigo_r_max_nsize,
                          robigo_r_ppsize);
}

/* R: main/startup.c:R_GetSaveAction, R_SetSaveAction */
SA_TYPE R_GetSaveAction(void) { return SaveAction; }
SA_TYPE R_SetSaveAction(SA_TYPE newval)
{
    SA_TYPE oldval = SaveAction;
    SaveAction = newval;
    if (rust_hooks.sync_save_action != NULL)
        rust_hooks.sync_save_action(newval);
    return oldval;
}

/* R: main/startup.c:R_SaveGlobalEnv, R_RestoreGlobalEnv */
void R_SaveGlobalEnv(void)
{
    R_SaveGlobalEnvToFile(".RData");
}

void R_RestoreGlobalEnv(void)
{
    if (RestoreAction == ROBIGO_SA_RESTORE)
        R_RestoreGlobalEnvFromFile(".RData", robigo_libr_quiet);
}

/* R: unix/system.c:R_setupHistory */
static char default_histfile[] = ".Rhistory";
void R_setupHistory(void)
{
    int value, ierr;
    char *p;
    if ((R_HistoryFile = getenv("R_HISTFILE")) == NULL)
        R_HistoryFile = default_histfile;
    R_HistorySize = 512;
    if ((p = getenv("R_HISTSIZE"))) {
        value = (int)robigo_decode2long(p, &ierr);
        if (ierr != 0 || value < 0)
            robigo_libr_show_message("WARNING: invalid R_HISTSIZE ignored;");
        else
            R_HistorySize = value;
    }
}

/* R: main/CommandLineArgs.c:R_common_command_line */
void R_common_command_line(int *pac, char **argv, Rstart Rp)
{
    int ac = *pac, newac = 1;
    long lval;
    char *p, **av = argv, msg[1024];
    Rboolean processing = 1;

    R_RestoreHistory = 1;
    /* R: main/CommandLineArgs.c:102-103 — verbatim GNU R 4.6.2 (`processing &&
     * **++av == '-'` short-circuits after `--args`; `commandArgs()` is still
     * intact because `Rf_initialize_R` records the raw argv beforehand and
     * stops processing remaining options at `--args`). */
    while (--ac) {
        if (processing && **++av == '-') {
            if (!strcmp(*av, "--version")) {
                if (rust_hooks.print_version != NULL) {
                    rust_hooks.print_version();
                } else {
                    static const char fallback[] = "R version 4.6.2 (robigo; pre-initialization)\n";
                    fwrite(fallback, 1, sizeof fallback - 1, stdout);
                    fflush(stdout);
                }
                exit(0);
            } else if (!strcmp(*av, "--args")) {
                argv[newac++] = *av;
                processing = 0;
            } else if (!strcmp(*av, "--save")) {
                Rp->SaveAction = ROBIGO_SA_SAVE;
            } else if (!strcmp(*av, "--no-save")) {
                Rp->SaveAction = ROBIGO_SA_NOSAVE;
            } else if (!strcmp(*av, "--restore")) {
                Rp->RestoreAction = ROBIGO_SA_RESTORE;
            } else if (!strcmp(*av, "--no-restore")) {
                Rp->RestoreAction = ROBIGO_SA_NORESTORE;
                R_RestoreHistory = 0;
            } else if (!strcmp(*av, "--no-restore-data")) {
                Rp->RestoreAction = ROBIGO_SA_NORESTORE;
            } else if (!strcmp(*av, "--no-restore-history")) {
                R_RestoreHistory = 0;
            } else if (!strcmp(*av, "--silent") || !strcmp(*av, "--quiet") || !strcmp(*av, "-q")) {
                Rp->R_Quiet = 1;
            } else if (!strcmp(*av, "--vanilla")) {
                Rp->SaveAction = ROBIGO_SA_NOSAVE;
                Rp->RestoreAction = ROBIGO_SA_NORESTORE;
                R_RestoreHistory = 0;
                Rp->LoadSiteFile = 0;
                Rp->LoadInitFile = 0;
                Rp->NoRenviron = 1;
            } else if (!strcmp(*av, "--no-environ")) {
                Rp->NoRenviron = 1;
            } else if (!strcmp(*av, "--verbose")) {
                Rp->R_Verbose = 1;
            } else if (!strcmp(*av, "--no-echo") || !strcmp(*av, "--slave") || !strcmp(*av, "-s")) {
                Rp->R_Quiet = 1;
                Rp->R_NoEcho = 1;
                Rp->SaveAction = ROBIGO_SA_NOSAVE;
            } else if (!strcmp(*av, "--no-site-file")) {
                Rp->LoadSiteFile = 0;
            } else if (!strcmp(*av, "--no-init-file")) {
                Rp->LoadInitFile = 0;
            } else if (!strncmp(*av, "--encoding", 10)) {
                if (strlen(*av) < 12) {
                    if (ac > 1) { ac--; av++; p = *av; } else p = NULL;
                } else p = &(*av)[11];
                if (p == NULL)
                    robigo_libr_show_message("WARNING: no value given for --encoding");
                else
                    R_Suicide("robigo: the option '--encoding' is not implemented yet");
            } else if (!strcmp(*av, "-save") || !strcmp(*av, "-nosave") || !strcmp(*av, "-restore")
                       || !strcmp(*av, "-norestore") || !strcmp(*av, "-noreadline") || !strcmp(*av, "-quiet")
                       || !strcmp(*av, "-nsize") || !strcmp(*av, "-vsize") || !strncmp(*av, "--max-nsize", 11)
                       || !strncmp(*av, "--max-vsize", 11) || !strcmp(*av, "-V") || !strcmp(*av, "-n")
                       || !strcmp(*av, "-v")) {
                snprintf(msg, sizeof msg, "WARNING: option '%s' no longer supported", *av);
                robigo_libr_show_message(msg);
            } else if (!strncmp(*av, "--min-nsize", 11) || !strncmp(*av, "--min-vsize", 11)) {
                char *opt = *av;
                if (strlen(opt) < 13) {
                    if (ac > 1) { ac--; av++; p = *av; } else p = NULL;
                } else p = &opt[12];
                if (p == NULL) {
                    snprintf(msg, sizeof msg, "WARNING: no value given for '%s'", opt);
                    robigo_libr_show_message(msg);
                    break;
                }
                int ierr;
                size_t value = robigo_decode2long(p, &ierr);
                if (ierr) {
                    if (ierr < 0)
                        snprintf(msg, sizeof msg, "WARNING: '%s' value is invalid: ignored", opt);
                    else
                        snprintf(msg, sizeof msg, "WARNING: %s: too large and ignored", opt);
                    robigo_libr_show_message(msg);
                } else {
                    if (!strncmp(opt, "--min-nsize", 11)) Rp->nsize = value;
                    if (!strncmp(opt, "--min-vsize", 11)) Rp->vsize = value;
                }
            } else if (strncmp(*av, "--max-ppsize", 12) == 0) {
                char *opt = *av;
                if (strlen(opt) < 14) {
                    if (ac > 1) { ac--; av++; p = *av; } else p = NULL;
                } else p = &opt[13];
                if (p == NULL) {
                    robigo_libr_show_message("WARNING: no value given for '--max-ppsize'");
                    break;
                }
                lval = strtol(p, &p, 10);
                if (lval < 0)
                    robigo_libr_show_message("WARNING: '--max-ppsize' value is negative: ignored");
                else if (lval < 10000)
                    robigo_libr_show_message("WARNING: '--max-ppsize' value is too small: ignored");
                else if (lval > 500000)
                    robigo_libr_show_message("WARNING: '--max-ppsize' value is too large: ignored");
                else
                    Rp->ppsize = (size_t)lval;
            } else if (strncmp(*av, "--max-connections", 17) == 0) {
                char *opt = *av;
                if (strlen(opt) < 19) {
                    if (ac > 1) { ac--; av++; p = *av; } else p = NULL;
                } else p = &opt[18];
                if (p == NULL) {
                    robigo_libr_show_message("WARNING: no value given for '--max-connections'");
                    break;
                }
                lval = strtol(p, &p, 10);
                if (lval < 0)
                    robigo_libr_show_message("WARNING: '--max-connections' value is negative: ignored");
                else if (lval < 128)
                    robigo_libr_show_message("WARNING: '--max-connections' value is too small: ignored");
                else if (lval > 4096)
                    robigo_libr_show_message("WARNING: '--max-connections' value is too large: ignored");
                else if (lval > 128)
                    R_Suicide("robigo: the option '--max-connections' with value > 128 is not implemented yet");
                else
                    Rp->nconnections = (int)lval;
            } else {
                argv[newac++] = *av;
            }
        } else {
            argv[newac++] = *av;
        }
    }
    *pac = newac;
}

/* ---- R_ext/eventloop.h: input handlers (unix/sys-std.c) ---- */

#include <signal.h>
#include <setjmp.h>
#ifndef _WIN32
#include <sys/select.h>
#include <sys/time.h>
#else
#ifndef FD_SETSIZE
#define FD_SETSIZE 64
#endif
typedef struct {
    unsigned int fd_count;
    uintptr_t fd_array[FD_SETSIZE];
} robigo_win_fd_set;
struct robigo_win_timeval {
    long tv_sec;
    long tv_usec;
};
#endif

typedef void (*InputHandlerProc)(void *userData);
typedef struct _InputHandler {
    int activity;
    int fileDescriptor;
    InputHandlerProc handler;
    struct _InputHandler *next;
    int active;
    void *userData;
} InputHandler;

extern void Rf_error(const char *, ...);
extern void Rf_onintr(void);
extern void *R_chk_calloc(size_t, size_t);
extern void R_chk_free(void *);
extern int R_interrupts_pending;
extern int R_interrupts_suspended;

/* R: unix/sys-std.c (the handlers' list and the polled events) */
#define StdinActivity 2
static InputHandler BasicInputHandler = {StdinActivity, -1, NULL, NULL, 0, NULL};
InputHandler *R_InputHandlers = &BasicInputHandler;

static void nop(void) {}
void (*R_PolledEvents)(void) = nop;
int R_wait_usec = 0; /* 0 means no timeout */
void (*Rg_PolledEvents)(void) = nop;
int Rg_wait_usec = 0;

/* R: unix/sys-std.c:addInputHandler */
InputHandler *addInputHandler(InputHandler *handlers, int fd, InputHandlerProc handler, int activity)
{
    InputHandler *input, *tmp;
    /* (GNU R allocates the node first, so its error leaks the node: the
     * check comes first here, with the same error) */
    if (fd >= FD_SETSIZE)
        Rf_error("file descriptor is too large for select()");
    input = R_chk_calloc(1, sizeof(InputHandler));

    input->activity = activity;
    input->fileDescriptor = fd;
    input->handler = handler;

    tmp = handlers;

    if (handlers == NULL) {
        R_InputHandlers = input;
        return (input);
    }

    /* Go to the end of the list to append the new one.  */
    while (tmp->next != NULL)
        tmp = tmp->next;
    tmp->next = input;

    return (input);
}

/* R: unix/sys-std.c:removeInputHandler */
int removeInputHandler(InputHandler **handlers, InputHandler *it)
{
    InputHandler *tmp;

    if (it == NULL) return (0);

    if (*handlers == it) {
        *handlers = (*handlers)->next;
        R_chk_free(it);
        return (1);
    }

    tmp = *handlers;

    while (tmp) {
        if (tmp->next == it) {
            tmp->next = it->next;
            R_chk_free(it);
            return (1);
        }
        tmp = tmp->next;
    }

    return (0);
}

/* Whether R_InputHandlers holds a handler other than stdin's (lib.rs's
 * reader check: robigo's reader does not run them). */
int robigo_libr_input_handlers_beyond_stdin(void)
{
    for (InputHandler *h = R_InputHandlers; h != NULL; h = h->next)
        if (h != &BasicInputHandler)
            return 1;
    return 0;
}

/* R: unix/sys-std.c:getInputHandler */
InputHandler *getInputHandler(InputHandler *handlers, int fd)
{
    InputHandler *tmp;
    tmp = handlers;

    while (tmp != NULL) {
        if (tmp->fileDescriptor == fd)
            return (tmp);
        tmp = tmp->next;
    }

    return (tmp);
}

#ifndef _WIN32
static sigjmp_buf seljmpbuf;
static void (*oldSigintHandler)(int) = SIG_DFL;
typedef void (*sel_intr_handler_t)(void);

__attribute__((noreturn)) static void handleSelectInterrupt(int dummy)
{
    (void)dummy;
    signal(SIGINT, oldSigintHandler);
    siglongjmp(seljmpbuf, 1);
}

/* R: main/times.c:currentTime (wall-clock seconds) */
static double currentTime(void)
{
    struct timeval tv;
    gettimeofday(&tv, NULL);
    return (double)tv.tv_sec + 1e-6 * (double)tv.tv_usec;
}

/* R_SelectEx: select() that a SIGINT breaks out of, calling `intr`
 * (onintr by default) and retrying with what is left of the timeout.
 * R: unix/sys-std.c:R_SelectEx */
int R_SelectEx(int n, fd_set *readfds, fd_set *writefds, fd_set *exceptfds, struct timeval *timeout,
               void (*intr)(void))
{
    if (n >= FD_SETSIZE)
        Rf_error("file descriptor is too large for select()");

    if (timeout != NULL && timeout->tv_sec == 0 && timeout->tv_usec == 0)
        return select(n, readfds, writefds, exceptfds, timeout);
    else {
        volatile sel_intr_handler_t myintr = intr != NULL ? intr : Rf_onintr;
        volatile int old_interrupts_suspended = R_interrupts_suspended;
        volatile double base_time = currentTime();
        struct timeval tm;
        if (timeout != NULL)
            tm = *timeout;
    retry:
        if (sigsetjmp(seljmpbuf, 1)) {
            myintr();

            if (timeout != NULL) {
                double new_time = currentTime();
                double elapsed = new_time - base_time;
                base_time = new_time;
                time_t elapsed_sec = (time_t)elapsed;
                if (tm.tv_sec > elapsed_sec)
                    tm.tv_sec -= elapsed_sec;
                else
                    tm.tv_sec = 0;
                *timeout = tm;
            }

            goto retry;
        } else {
            int val;
            R_interrupts_suspended = 0;
            if (R_interrupts_pending)
                myintr();
            oldSigintHandler = signal(SIGINT, handleSelectInterrupt);
            val = select(n, readfds, writefds, exceptfds, timeout);
            signal(SIGINT, oldSigintHandler);
            R_interrupts_suspended = old_interrupts_suspended;
            return val;
        }
    }
}

/* R: unix/sys-std.c:setSelectMask */
static int setSelectMask(InputHandler *handlers, fd_set *readMask)
{
    int maxfd = -1;
    InputHandler *tmp = handlers;
    FD_ZERO(readMask);

    /* If we are dealing with BasicInputHandler always put stdin */
    if (handlers == &BasicInputHandler) {
        handlers->fileDescriptor = fileno(stdin);
        if (handlers->fileDescriptor >= FD_SETSIZE)
            Rf_error("file descriptor is too large for select()");
    }

    while (tmp) {
        FD_SET(tmp->fileDescriptor, readMask);
        maxfd = maxfd < tmp->fileDescriptor ? tmp->fileDescriptor : maxfd;
        tmp = tmp->next;
    }

    return (maxfd);
}

/* R: unix/sys-std.c:R_checkActivityEx, R_checkActivity */
static fd_set *R_checkActivityEx(int usec, int ignore_stdin, void (*intr)(void))
{
    int maxfd;
    struct timeval tv;
    static fd_set readMask;

    if (R_interrupts_pending) {
        if (intr != NULL) intr();
        else Rf_onintr();
    }

    tv.tv_sec = usec / 1000000;
    tv.tv_usec = usec % 1000000;
    maxfd = setSelectMask(R_InputHandlers, &readMask);
    if (ignore_stdin)
        FD_CLR(fileno(stdin), &readMask);
    if (R_SelectEx(maxfd + 1, &readMask, NULL, NULL, (usec >= 0) ? &tv : NULL, intr) > 0)
        return (&readMask);
    else
        return (NULL);
}

fd_set *R_checkActivity(int usec, int ignore_stdin)
{
    return R_checkActivityEx(usec, ignore_stdin, NULL);
}

/* R: unix/sys-std.c:R_runHandlers */
void R_runHandlers(InputHandler *handlers, fd_set *readMask)
{
    InputHandler *tmp = handlers, *next;

    if (readMask == NULL) {
        Rg_PolledEvents();
        R_PolledEvents();
    } else
        while (tmp) {
            /* Do this way as the handler function might call
               removeInputHandlers */
            next = tmp->next;
            if (FD_ISSET(tmp->fileDescriptor, readMask) && tmp->handler != NULL)
                tmp->handler((void *)tmp->userData);
            tmp = next;
        }
}

/* R: unix/sys-std.c:getSelectedHandler */
InputHandler *getSelectedHandler(InputHandler *handlers, fd_set *readMask)
{
    InputHandler *tmp = handlers;

    if (handlers == &BasicInputHandler && handlers->next)
        tmp = handlers->next;

    while (tmp) {
        if (FD_ISSET(tmp->fileDescriptor, readMask))
            return tmp;
        tmp = tmp->next;
    }
    if (handlers && FD_ISSET(handlers->fileDescriptor, readMask))
        return handlers;

    return NULL;
}
#else
int R_SelectEx(int n, robigo_win_fd_set *readfds, robigo_win_fd_set *writefds, robigo_win_fd_set *exceptfds,
               struct robigo_win_timeval *timeout, void (*intr)(void))
{
    (void)n; (void)readfds; (void)writefds; (void)exceptfds; (void)timeout; (void)intr;
    Rf_error("R_SelectEx is not supported on Windows");
    return -1;
}

robigo_win_fd_set *R_checkActivity(int usec, int ignore_stdin)
{
    (void)usec; (void)ignore_stdin;
    return NULL;
}

void R_runHandlers(InputHandler *handlers, robigo_win_fd_set *readMask)
{
    (void)handlers;
    if (readMask == NULL) {
        Rg_PolledEvents();
        R_PolledEvents();
    }
}

InputHandler *getSelectedHandler(InputHandler *handlers, robigo_win_fd_set *readMask)
{
    (void)handlers; (void)readMask;
    return NULL;
}
#endif

/* R: unix/sys-unix.c:R_setStartTime (robigo-rtcore's TimeLimits::new records
 * the isolate's start time when setup_Rmainloop creates it). */
void R_setStartTime(void) {}

/* ---- Defn.h's R_GlobalContext ---- */

/* GNU R's current RCNTXT. robigo's contexts are not RCNTXTs (it has no
 * such struct to point at), so this stays NULL: applications that declare
 * it (rpy2's API mode) link, and one that reads it finds no context. */
void *R_GlobalContext = NULL;

/* Keep every function and data global exported from `embed.c` live across
 * `--gc-sections` (ELF) and `-dead_strip` (Mach-O) when Cargo links
 * `robigo-libr` as a `cdylib` without `--whole-archive`.
 *
 * `scripts/check-exports.py --target libr` (run by `lint` and the `embedding`
 * test suite) verifies every symbol in `libr-exports.ver` / `libr-exports.exp`
 * is present in the linked `libR.so` / `libR.dylib`, so any `embed.c` symbol
 * missing from this keep list fails CI immediately rather than silently
 * disappearing at load time. */
static const void *const robigo_libr_embed_exports[] = {
    (const void *)R_Suicide,
    (const void *)R_WriteConsole,
    (const void *)R_WriteConsoleEx,
    (const void *)R_ResetConsole,
    (const void *)R_CleanUp,
    (const void *)R_HomeDir,
    (const void *)fpu_setup,
    (const void *)Rf_CleanEd,
    (const void *)Rf_initEmbeddedR,
    (const void *)Rf_mainloop,
    (const void *)R_SizeFromEnv,
    (const void *)R_DefParamsEx,
    (const void *)R_DefParams,
    (const void *)R_SetParams,
    (const void *)R_GetSaveAction,
    (const void *)R_SetSaveAction,
    (const void *)R_SaveGlobalEnv,
    (const void *)R_RestoreGlobalEnv,
    (const void *)R_setupHistory,
    (const void *)R_common_command_line,
    (const void *)addInputHandler,
    (const void *)removeInputHandler,
    (const void *)getInputHandler,
    (const void *)R_SelectEx,
    (const void *)R_checkActivity,
    (const void *)R_runHandlers,
    (const void *)getSelectedHandler,
    (const void *)R_setStartTime,
    (const void *)&R_Interactive,
    (const void *)&R_NoEcho,
    (const void *)&R_Consolefile,
    (const void *)&R_Outputfile,
    (const void *)&R_running_as_main_program,
    (const void *)&R_SignalHandlers,
    (const void *)&R_Home,
    (const void *)&R_TempDir,
    (const void *)&R_DirtyImage,
    (const void *)&R_GUIType,
    (const void *)&R_HistoryFile,
    (const void *)&R_HistorySize,
    (const void *)&R_RestoreHistory,
    (const void *)&SaveAction,
    (const void *)&RestoreAction,
    (const void *)&ptr_R_Suicide,
    (const void *)&ptr_R_ShowMessage,
    (const void *)&ptr_R_ReadConsole,
    (const void *)&ptr_R_WriteConsole,
    (const void *)&ptr_R_WriteConsoleEx,
    (const void *)&ptr_R_ResetConsole,
    (const void *)&ptr_R_FlushConsole,
    (const void *)&ptr_R_ClearerrConsole,
    (const void *)&ptr_R_Busy,
    (const void *)&ptr_R_CleanUp,
    (const void *)&ptr_R_ShowFiles,
    (const void *)&ptr_R_ChooseFile,
    (const void *)&ptr_R_EditFile,
    (const void *)&ptr_R_EditFiles,
    (const void *)&ptr_R_ProcessEvents,
    (const void *)&R_timeout_handler,
    (const void *)&R_timeout_val,
    (const void *)&R_InputHandlers,
    (const void *)&R_PolledEvents,
    (const void *)&R_wait_usec,
    (const void *)&Rg_PolledEvents,
    (const void *)&Rg_wait_usec,
    (const void *)&R_GlobalContext,
    (const void *)&R_GlobalEnv,
    (const void *)&R_EmptyEnv,
    (const void *)&R_BaseEnv,
    (const void *)&R_BaseNamespace,
    (const void *)&R_NamespaceRegistry,
    (const void *)&R_UnboundValue,
    (const void *)&R_MissingArg,
    (const void *)&R_NaString,
    (const void *)&R_BlankString,
    (const void *)&R_BlankScalarString,
    (const void *)&R_Srcref,
#define ROBIGO_LIBR_KEEP_SYM(name, str) (const void *)&name,
    ROBIGO_CAPI_SYMBOLS(ROBIGO_LIBR_KEEP_SYM)
#undef ROBIGO_LIBR_KEEP_SYM
};

static void robigo_libr_keep_exports(void)
{
    const void *const *volatile p = robigo_libr_embed_exports;
    (void)*p;
}
