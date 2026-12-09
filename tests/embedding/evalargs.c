/* A program that embeds R the way GNU R's tests/Embedding programs do
 * (Rf_initEmbeddedR, R_tryEval, Rf_endEmbeddedR), built against the R
 * headers: it registers a routine of its own in the embedding DllInfo
 * (R_getEmbeddingDllInfo, as rpy2 does), evaluates each argument as R
 * code, prints each value, and says on stderr which ones failed.
 * tests/embedding/cases runs it. */
#include <stdio.h>
#include <Rinternals.h>
#include <Rembedded.h>
#include <R_ext/Parse.h>
#include <R_ext/Rdynload.h>

/* .Call("host_answer", PACKAGE = "(embedding)") */
static SEXP host_answer(void)
{
    return ScalarInteger(42);
}

static const R_CallMethodDef host_calls[] = {
    {"host_answer", (DL_FUNC) &host_answer, 0},
    {NULL, NULL, 0}
};

int main(int argc, char **argv)
{
    char *rargv[] = {"R", "--silent", "--no-save"};
    Rf_initEmbeddedR(3, rargv);
    R_registerRoutines(R_getEmbeddingDllInfo(), NULL, host_calls, NULL, NULL);
    for (int i = 1; i < argc; i++) {
        ParseStatus status;
        SEXP ex = PROTECT(R_ParseVector(PROTECT(mkString(argv[i])), -1, &status, R_NilValue));
        if (status != PARSE_OK) {
            fprintf(stderr, "[host] argument %d does not parse\n", i);
            fflush(stderr);
            UNPROTECT(2);
            continue;
        }
        for (R_xlen_t j = 0; j < XLENGTH(ex); j++) {
            int err;
            SEXP v = R_tryEval(VECTOR_ELT(ex, j), R_GlobalEnv, &err);
            if (err) {
                fprintf(stderr, "[host] argument %d failed\n", i);
                fflush(stderr);
            } else {
                PROTECT(v);
                Rf_PrintValue(v);
                UNPROTECT(1);
            }
        }
        UNPROTECT(2);
    }
    Rf_endEmbeddedR(0);
    return 0;
}
