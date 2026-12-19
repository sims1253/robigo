/* Application-driven REPL via run_Rmainloop() with custom ptr_R_ReadConsole,
 * ptr_R_WriteConsoleEx, ptr_R_Busy, ptr_R_ResetConsole, ptr_R_FlushConsole,
 * ptr_R_ClearerrConsole, and ptr_R_CleanUp: verifies multi-line expressions,
 * readline(), uncaught R errors, parse errors, Rf_jump_to_toplevel(), an
 * Rf_error() raised inside ptr_R_ReadConsole, and EOF -> ptr_R_CleanUp. */
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#define R_INTERFACE_PTRS 1
#include <R.h>
#include <Rinternals.h>
#include <Rembedded.h>
#include <Rinterface.h>
#include <R_ext/Rdynload.h>

static const char *script[] = {
    "1 + 2\n",
    "x <- (\n",
    "  10 + 20)\n",
    "x\n",
    "stop(\"boom\")\n",
    "1 + )\n",
    "readline(\"ask: \")\n",
    "  hello world  \n",
    "100 + 23\n",
    ".Call(\"C_jump_top\")\n",
    "42L\n",
    "__RAISE_READ_ERROR__",
    "99L\n",
    NULL
};
static int idx = 0;

static int my_read(const char *prompt, unsigned char *buf, int len, int hist)
{
    printf("[read prompt=%s hist=%d]\n", prompt, hist);
    fflush(stdout);
    if (!script[idx])
        return 0;
    const char *line = script[idx++];
    if (strcmp(line, "__RAISE_READ_ERROR__") == 0) {
        Rf_error("read callback error");
    }
    snprintf((char *)buf, (size_t)len, "%s", line);
    return 1;
}

static void my_write_ex(const char *buf, int len, int otype)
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

static void my_busy(int which)
{
    printf("[busy %d]\n", which);
    fflush(stdout);
}
static void my_reset(void) { printf("[reset]\n"); fflush(stdout); }
static void my_flush(void) { printf("[flush]\n"); fflush(stdout); }
static void my_clearerr(void) { printf("[clearerr]\n"); fflush(stdout); }

static void my_cleanup(SA_TYPE saveact, int status, int runLast)
{
    printf("[cleanup saveact=%d status=%d runLast=%d]\n", (int)saveact, status, runLast);
    fflush(stdout);
    Rf_endEmbeddedR(0);
    exit(status);
}

static SEXP C_jump_top(void)
{
    Rf_jump_to_toplevel();
    return R_NilValue;
}

static const R_CallMethodDef host_calls[] = {
    {"C_jump_top", (DL_FUNC)&C_jump_top, 0},
    {NULL, NULL, 0}
};

int main(void)
{
    char *rargv[] = {"R", "--silent", "--no-save"};
    Rf_initialize_R(3, rargv);
    R_Interactive = 1;
    R_Outputfile = NULL;
    R_Consolefile = NULL;
    ptr_R_WriteConsole = NULL;
    ptr_R_WriteConsoleEx = my_write_ex;
    ptr_R_ReadConsole = my_read;
    ptr_R_Busy = my_busy;
    ptr_R_ResetConsole = my_reset;
    ptr_R_FlushConsole = my_flush;
    ptr_R_ClearerrConsole = my_clearerr;
    ptr_R_CleanUp = my_cleanup;
    setup_Rmainloop();
    R_registerRoutines(R_getEmbeddingDllInfo(), NULL, host_calls, NULL, NULL);

    run_Rmainloop();
    return 99;
}
