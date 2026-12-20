/* R_DefParamsEx / R_SizeFromEnv / R_SetParams with non-default vsize, nsize,
 * max_vsize, max_nsize, and ppsize: verifies GNU R's validation warnings,
 * mem.maxVSize(), mem.maxNSize(), and custom protect-stack size enforcement. */
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#define R_INTERFACE_PTRS 1
#include <R.h>
#include <Rinternals.h>
#include <Rembedded.h>
#include <Rinterface.h>
#include <R_ext/RStartup.h>
#include <R_ext/Parse.h>
#include <R_ext/Rdynload.h>

static void show_message(const char *s)
{
    printf("[msg] %s", s);
    if (!s[0] || s[strlen(s) - 1] != '\n')
        putchar('\n');
    fflush(stdout);
}

static SEXP C_protect_n(SEXP n_sexp)
{
    int n = Rf_asInteger(n_sexp);
    for (int i = 0; i < n; i++)
        PROTECT(R_NilValue);
    UNPROTECT(n);
    return Rf_ScalarInteger(n);
}

static const R_CallMethodDef host_calls[] = {
    {"C_protect_n", (DL_FUNC)&C_protect_n, 1},
    {NULL, NULL, 0}
};

static void eval_print(const char *code)
{
    ParseStatus status;
    SEXP ex = PROTECT(R_ParseVector(PROTECT(Rf_mkString(code)), -1, &status, R_NilValue));
    if (status != PARSE_OK) {
        printf("[parse failed] %s\n", code);
        UNPROTECT(2);
        return;
    }
    for (R_xlen_t j = 0; j < XLENGTH(ex); j++) {
        int err = 0;
        SEXP v = R_tryEval(VECTOR_ELT(ex, j), R_GlobalEnv, &err);
        if (err) {
            printf("[eval err] %s\n", code);
        } else {
            PROTECT(v);
            Rf_PrintValue(v);
            UNPROTECT(1);
        }
    }
    UNPROTECT(2);
}

int main(void)
{
    char *rargv[] = {"R", "--silent", "--no-save"};
    Rf_initialize_R(3, rargv);
    ptr_R_ShowMessage = show_message;

    structRstart rp;
    printf("def_neg=%d def_ok=%d def_hi=%d\n",
           R_DefParamsEx(&rp, -1), R_DefParamsEx(&rp, 0), R_DefParamsEx(&rp, 2));
    fflush(stdout);

    /* Out-of-range sizes emit GNU R's warnings and fall back cleanly. */
    R_DefParams(&rp);
    rp.R_Quiet = 1;
    rp.SaveAction = SA_NOSAVE;
    rp.vsize = 100;      /* ridiculously low -> Megabytes assumed (100M) */
    rp.nsize = 10;       /* too small -> default */
    rp.max_vsize = 1024; /* smaller than vsize -> ignored */
    rp.max_nsize = 10;   /* smaller than nsize -> ignored */
    R_SetParams(&rp);

    /* Now set explicit valid non-default sizes. */
    R_DefParams(&rp);
    rp.R_Quiet = 1;
    rp.R_Interactive = 1;
    rp.SaveAction = SA_NOSAVE;
    rp.RestoreAction = SA_NORESTORE;
    rp.vsize = 80UL * 1048576UL;
    rp.nsize = 400000UL;
    rp.max_vsize = 512UL * 1048576UL;
    rp.max_nsize = 2000000UL;
    rp.ppsize = 12000UL;
    R_SetParams(&rp);

    setup_Rmainloop();
    R_registerRoutines(R_getEmbeddingDllInfo(), NULL, host_calls, NULL, NULL);

    eval_print("mem.maxVSize()");
    eval_print("mem.maxNSize()");
    eval_print(".Call('C_protect_n', 11500L)");
    eval_print("tryCatch(.Call('C_protect_n', 12050L), error = function(e) conditionMessage(e))");

    Rf_endEmbeddedR(0);
    return 0;
}
