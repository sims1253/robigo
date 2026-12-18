/* A program whose front-end callbacks call back into R, as an embedding
 * application's do (rpy2's ptr_R_ProcessEvents runs Python, which may call
 * R again): built against the R headers, it sets ptr_R_ProcessEvents and
 * ptr_R_FlushConsole after Rf_initEmbeddedR, then evaluates R code that
 * reaches them (process.events(), flush.console()). Armed by the host,
 * the events callback evaluates R code through the API, prints the value
 * and allocates enough to collect while it runs; the flush callback raises
 * an R error with Rf_error, which the R code that called flush.console()
 * catches. Each callback disarms itself, so that the calls GNU R makes on
 * its own (R_CheckUserInterrupt's R_ProcessEvents) do not change the
 * output. tests/embedding/cases runs it. */
#include <stdio.h>
#define R_INTERFACE_PTRS 1
#include <Rinternals.h>
#include <Rembedded.h>
#include <Rinterface.h>
#include <R_ext/Parse.h>

static int events_armed, flush_armed;

/* Parse and evaluate `code` in the global environment: its last value,
 * or NULL after an error (reported on stderr). */
static SEXP eval_string(const char *code)
{
    ParseStatus status;
    SEXP ex = PROTECT(R_ParseVector(PROTECT(mkString(code)), -1, &status, R_NilValue));
    SEXP v = R_NilValue;
    if (status != PARSE_OK) {
        fprintf(stderr, "[host] does not parse: %s\n", code);
        fflush(stderr);
        UNPROTECT(2);
        return NULL;
    }
    for (R_xlen_t j = 0; j < XLENGTH(ex); j++) {
        int err;
        v = R_tryEval(VECTOR_ELT(ex, j), R_GlobalEnv, &err);
        if (err) {
            fprintf(stderr, "[host] failed: %s\n", code);
            fflush(stderr);
            UNPROTECT(2);
            return NULL;
        }
    }
    UNPROTECT(2);
    return v;
}

static void process_events(void)
{
    if (!events_armed)
        return;
    events_armed = 0;
    printf("[events] in the callback\n");
    fflush(stdout);
    SEXP v = eval_string("x <- sum(1:10); paste('sum is', x)");
    if (v) {
        PROTECT(v);
        /* enough allocation to collect with v held */
        for (int i = 0; i < 2000; i++)
            allocVector(REALSXP, 1000);
        Rf_PrintValue(v);
        UNPROTECT(1);
    }
}

static void flush_console(void)
{
    if (!flush_armed)
        return;
    flush_armed = 0;
    Rf_error("from the flush callback");
}

static void eval_print(const char *code)
{
    SEXP v = eval_string(code);
    if (v) {
        PROTECT(v);
        Rf_PrintValue(v);
        UNPROTECT(1);
    }
}

int main(void)
{
    char *rargv[] = {"R", "--silent", "--no-save"};
    Rf_initEmbeddedR(3, rargv);
    ptr_R_ProcessEvents = process_events;
    ptr_R_FlushConsole = flush_console;

    events_armed = 1;
    eval_print("process.events(); c(after = 'process.events')");
    eval_print("x");

    flush_armed = 1;
    eval_print("tryCatch({ flush.console(); 'not reached' }, error = function(e) conditionMessage(e))");
    eval_print("'R goes on'");

    Rf_endEmbeddedR(0);
    return 0;
}
