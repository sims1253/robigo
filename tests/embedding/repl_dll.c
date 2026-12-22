/* Application-driven per-statement REPL via R_ReplDLLinit() / R_ReplDLLdo1():
 * exercises normal eval (ret 1), semicolon-separated statements on one read,
 * incomplete multi-line expressions (PARSE_INCOMPLETE -> ret 2, continue
 * prompt), runtime errors, parse errors, recovery, and EOF (ret -1).
 *
 * Default mode runs each R_ReplDLLdo1() under R_ToplevelExec (portable across
 * GNU R 4.6.2 and robigo). With "--direct", calls R_ReplDLLdo1() directly in
 * `while (R_ReplDLLdo1() > 0)` to verify robigo's top-level recovery without
 * an outer R_ToplevelExec. */
#include <stdio.h>
#include <string.h>
#define R_INTERFACE_PTRS 1
#include <R.h>
#include <Rinternals.h>
#include <Rembedded.h>
#include <Rinterface.h>

static const char *lines[] = {
    "1 + 2\n",
    "a <- 10; a + 5\n",
    "y <- (\n",
    "  7 * 6)\n",
    "y\n",
    "stop(\"dll boom\")\n",
    "1 + )\n",
    "y + 1\n",
    NULL
};
static const char *quit_lines[] = {
    ".Last <- function() stop(\"dll last failed\")\n",
    "f <- function() { on.exit(cat(\"ONEXIT\\n\")); q(\"no\") }\n",
    "f(); cat(\"AFTER\\n\")\n",
    "cat(\"still-here\\n\")\n",
    NULL
};
static const char **active_lines = lines;
static int idx = 0;

static int my_read(const char *prompt, unsigned char *buf, int len, int hist)
{
    printf("[read prompt=%s hist=%d]\n", prompt, hist);
    fflush(stdout);
    if (!active_lines[idx])
        return 0;
    snprintf((char *)buf, (size_t)len, "%s", active_lines[idx++]);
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

static void step(void *data)
{
    int *res = (int *)data;
    *res = R_ReplDLLdo1();
}

int main(int argc, char **argv)
{
    int quit_recovery = (argc > 1 && strcmp(argv[1], "--quit-recovery") == 0);
    int direct = (argc > 1 && (strcmp(argv[1], "--direct") == 0 || quit_recovery));
    if (quit_recovery)
        active_lines = quit_lines;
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
    setup_Rmainloop();

    R_ReplDLLinit();
    int iter = 0;
    if (direct) {
        int r;
        while ((r = R_ReplDLLdo1()) > 0) {
            printf("[direct iter %d ret=%d]\n", ++iter, r);
            fflush(stdout);
            if (iter > 30)
                break;
        }
        printf("[direct done ret=%d]\n", r);
        fflush(stdout);
    } else {
        for (;;) {
            int r = -999;
            Rboolean ok = R_ToplevelExec(step, &r);
            printf("[iter %d ok=%d ret=%d]\n", ++iter, (int)ok, r);
            fflush(stdout);
            if (ok && r <= 0)
                break;
            if (!ok)
                R_ReplDLLinit();
            if (iter > 30)
                break;
        }
    }
    Rf_endEmbeddedR(0);
    return 0;
}
