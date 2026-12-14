/* A shared object whose constructor probes loader-lock guards via `tryCatch`
 * inside `R_tryEval`:
 * - `date()`, `as.POSIXlt(..., tz = "Europe/Berlin")`, `Sys.setenv(...)`, and
 *   `parallel:::mcfork()` must each raise their loader refusal instead of
 *   deadlocking on `ENV` / `TzSessionLock` / atfork `prepare`.
 * - `Sys.getenv("ROBIGO_DLGUARD_PROBE")` must reuse the outer shared `ENV`
 *   hold and return the expected value. */
#include <R.h>
#include <Rinternals.h>
#include <R_ext/Rdynload.h>

static SEXP results_vec = NULL;

static SEXP eval_probe_r(const char *code)
{
    int err = 0;
    /* eval(parse(text = code), envir = .GlobalEnv) wrapped in tryCatch in R */
    SEXP parse_call = PROTECT(Rf_lang2(Rf_install("parse"), Rf_mkString(code)));
    SET_TAG(CDR(parse_call), Rf_install("text"));
    SEXP exprs = PROTECT(R_tryEvalSilent(parse_call, R_GlobalEnv, &err));
    if (err || TYPEOF(exprs) != EXPRSXP || Rf_length(exprs) < 1) {
        UNPROTECT(2);
        return Rf_mkChar("<parse-failed>");
    }
    SEXP val = PROTECT(R_tryEvalSilent(VECTOR_ELT(exprs, 0), R_GlobalEnv, &err));
    SEXP out = (err || TYPEOF(val) != STRSXP || Rf_length(val) < 1)
        ? Rf_mkChar("<eval-failed>")
        : STRING_ELT(val, 0);
    UNPROTECT(3);
    return out;
}

__attribute__((constructor)) static void dlguard_init(void)
{
    const char *probes[5] = {
        "tryCatch({ date(); 'UNEXPECTED_OK' }, error = function(e) conditionMessage(e))",
        "tryCatch({ as.POSIXlt('2020-01-01', tz = 'Europe/Berlin'); 'UNEXPECTED_OK' }, error = function(e) conditionMessage(e))",
        "tryCatch({ Sys.setenv(ROBIGO_DLGUARD_TEST = '1'); 'UNEXPECTED_OK' }, error = function(e) conditionMessage(e))",
        "tryCatch({ parallel:::mcfork(); 'UNEXPECTED_OK' }, error = function(e) conditionMessage(e))",
        "tryCatch(Sys.getenv('ROBIGO_DLGUARD_PROBE'), error = function(e) paste0('ERR:', conditionMessage(e)))"
    };
    SEXP v = Rf_allocVector(STRSXP, 5);
    R_PreserveObject(v);
    for (int i = 0; i < 5; i++) {
        SET_STRING_ELT(v, i, eval_probe_r(probes[i]));
    }
    results_vec = v;
}

__attribute__((destructor)) static void dlguard_fini(void)
{
    if (results_vec != NULL) {
        R_ReleaseObject(results_vec);
        results_vec = NULL;
    }
}

SEXP dlguard_results(void)
{
    return results_vec;
}

static const R_CallMethodDef CallEntries[] = {
    {"dlguard_results", (DL_FUNC)&dlguard_results, 0},
    {NULL, NULL, 0}
};

void R_init_dl_guard(DllInfo *dll)
{
    R_registerRoutines(dll, NULL, CallEntries, NULL, NULL);
    R_useDynamicSymbols(dll, FALSE);
}
