/* A program that embeds R the way rpy2's ABI mode and other language
 * bridges do: no R headers, libR.so loaded with dlopen(RTLD_LOCAL) from
 * $EMBED_LIBR_SO, every function and global found with dlsym, the start
 * split into Rf_initialize_R / setup_Rmainloop with the console routed
 * through ptr_R_WriteConsoleEx in between, and R_GlobalEnv read as data.
 * Like rpy2 it also sets R_CStackLimit = (uintptr_t)-1 (no C stack check)
 * before setup_Rmainloop, which the .Rprofile it writes reports from the
 * start, and replaces the other console callbacks with ones that mark
 * their calls. After the start it writes R_Interactive and asks R
 * interactive(), calls R_ShowMessage, flush.console() and
 * process.events(). Then it evaluates each argument as R code like
 * evalargs.c, its console callback marks which stream R wrote to, and it
 * ends R as rpy2's endr does (R_dot_Last, R_RunExitFinalizers, Rf_CleanEd,
 * R_CleanTempDir) and says whether R_TempDir is gone. */
#include <dlfcn.h>
#include <stdint.h>
#include <stdio.h>
#include <unistd.h>
#include <stdlib.h>
#include <string.h>

typedef void *SEXP;

/* Marks each line, and each change of stream within one, with the stream
 * R wrote it to: where R splits its output into calls is its own. */
static void write_console_ex(const char *buf, int len, int otype)
{
    static int last = -1, bol = 1;
    for (int i = 0; i < len; i++) {
        if (bol || otype != last)
            printf("%s", otype ? "[err] " : "[out] ");
        putchar(buf[i]);
        bol = buf[i] == '\n';
        last = otype;
    }
    fflush(stdout);
}

static void show_message(const char *s)
{
    printf("[message] %s\n", s);
    fflush(stdout);
}
static void reset_console(void) { printf("[reset]\n"); fflush(stdout); }
static void flush_console(void) { printf("[flush]\n"); fflush(stdout); }
static void clearerr_console(void) { printf("[clearerr]\n"); fflush(stdout); }
static int events;
static void process_events(void) { events++; }

int main(int argc, char **argv)
{
    const char *path = getenv("EMBED_LIBR_SO");
    if (!path) {
        fprintf(stderr, "dlopen: set EMBED_LIBR_SO\n");
        return 1;
    }
    void *h = dlopen(path, RTLD_NOW | RTLD_LOCAL);
    if (!h) {
        fprintf(stderr, "dlopen: %s\n", dlerror());
        return 1;
    }
#define SYM(type, name) \
    __typeof__(type) name = (__typeof__(type)) dlsym(h, #name); \
    if (!name) { \
        fprintf(stderr, "dlsym %s: %s\n", #name, dlerror()); \
        return 1; \
    }
    SYM(int (*)(int, char **), Rf_initialize_R)
    SYM(void (*)(void), setup_Rmainloop)
    SYM(void (*)(void), R_dot_Last)
    SYM(void (*)(void), R_RunExitFinalizers)
    SYM(void (*)(void), Rf_CleanEd)
    SYM(void (*)(void), R_CleanTempDir)
    SYM(char **, R_TempDir)
    SYM(SEXP (*)(const char *), Rf_mkString)
    SYM(SEXP (*)(SEXP, int, int *, SEXP), R_ParseVector)
    SYM(SEXP (*)(SEXP, SEXP, int *), R_tryEval)
    SYM(void (*)(SEXP), Rf_PrintValue)
    SYM(SEXP (*)(SEXP, long), VECTOR_ELT)
    SYM(long (*)(SEXP), Rf_xlength)
    SYM(SEXP (*)(SEXP), Rf_protect)
    SYM(void (*)(int), Rf_unprotect)
    SYM(SEXP *, R_GlobalEnv)
    SYM(SEXP *, R_NilValue)
    SYM(int *, R_Interactive)
    SYM(int *, R_SignalHandlers)
    SYM(FILE **, R_Outputfile)
    SYM(FILE **, R_Consolefile)
    SYM(void (**)(const char *, int), ptr_R_WriteConsole)
    SYM(void (**)(const char *, int, int), ptr_R_WriteConsoleEx)
    SYM(void (**)(const char *), ptr_R_ShowMessage)
    SYM(void (**)(void), ptr_R_ResetConsole)
    SYM(void (**)(void), ptr_R_FlushConsole)
    SYM(void (**)(void), ptr_R_ClearerrConsole)
    SYM(void (**)(void), ptr_R_ProcessEvents)
    SYM(uintptr_t *, R_CStackLimit)
    SYM(void (*)(const char *), R_ShowMessage)
#undef SYM

    /* the user profile R reads from the working directory at its start */
    FILE *prof = fopen(".Rprofile", "w");
    if (!prof) {
        perror("dlopen: .Rprofile");
        return 1;
    }
    fputs("cat('[profile] C stack size:', Cstack_info()[['size']], '\\n')\n", prof);
    fclose(prof);

    char *rargv[] = {"R", "--silent", "--no-save"};
    *R_SignalHandlers = 0;
    Rf_initialize_R(3, rargv);
    *R_CStackLimit = (uintptr_t)-1;
    *R_Outputfile = NULL;
    *R_Consolefile = NULL;
    *ptr_R_WriteConsole = NULL;
    *ptr_R_WriteConsoleEx = write_console_ex;
    *ptr_R_ShowMessage = show_message;
    *ptr_R_ResetConsole = reset_console;
    *ptr_R_FlushConsole = flush_console;
    *ptr_R_ClearerrConsole = clearerr_console;
    *ptr_R_ProcessEvents = process_events;
    setup_Rmainloop();
    printf("[host] R_CStackLimit after setup_Rmainloop: %s\n", *R_CStackLimit == (uintptr_t)-1 ? "-1" : "set");

#define EVAL(code) \
    do { \
        int status_, err_; \
        SEXP ex_ = Rf_protect(R_ParseVector(Rf_protect(Rf_mkString(code)), -1, &status_, *R_NilValue)); \
        for (long j_ = 0; status_ == 1 && j_ < Rf_xlength(ex_); j_++) { \
            SEXP v_ = R_tryEval(VECTOR_ELT(ex_, j_), *R_GlobalEnv, &err_); \
            if (err_) \
                printf("[host] %s failed\n", code); \
            else { \
                Rf_protect(v_); \
                Rf_PrintValue(v_); \
                Rf_unprotect(1); \
            } \
        } \
        Rf_unprotect(2); \
    } while (0)

    printf("[host] R_Interactive = %d\n", *R_Interactive);
    EVAL("interactive()");
    *R_Interactive = 0;
    printf("[host] R_Interactive = 0\n");
    EVAL("interactive()");
    *R_Interactive = 1;
    printf("[host] R_Interactive = 1\n");
    EVAL("interactive()");
    R_ShowMessage("from the host");
    EVAL("flush.console()");
    events = 0;
    EVAL("for (i in 1:100000) NULL");
    printf("[host] R_ProcessEvents in a loop: %s\n", events ? "yes" : "no");
    events = 0;
    EVAL("process.events()");
    printf("[host] R_ProcessEvents in process.events(): %s\n", events ? "yes" : "no");

    for (int i = 1; i < argc; i++) {
        int status;
        SEXP ex = Rf_protect(R_ParseVector(Rf_protect(Rf_mkString(argv[i])), -1, &status, *R_NilValue));
        if (status != 1 /* PARSE_OK */) {
            printf("[host] argument %d does not parse\n", i);
            Rf_unprotect(2);
            continue;
        }
        for (long j = 0; j < Rf_xlength(ex); j++) {
            int err;
            SEXP v = R_tryEval(VECTOR_ELT(ex, j), *R_GlobalEnv, &err);
            if (err) {
                printf("[host] argument %d failed\n", i);
            } else {
                Rf_protect(v);
                Rf_PrintValue(v);
                Rf_unprotect(1);
            }
        }
        Rf_unprotect(2);
    }
    char tmp[4096];
    snprintf(tmp, sizeof tmp, "%s", *R_TempDir ? *R_TempDir : "");
    R_dot_Last();
    R_RunExitFinalizers();
    Rf_CleanEd();
    R_CleanTempDir();
    printf("[host] R_TempDir removed: %s\n", tmp[0] && access(tmp, F_OK) != 0 ? "yes" : "no");
    fflush(stdout);
    return 0;
}
