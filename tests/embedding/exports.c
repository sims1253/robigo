/* Remaining libR embedding exports used by rpy2, RInside, and extendr:
 * R_setStartTime, R_common_command_line, R_setupHistory, R_GetSaveAction /
 * R_SetSaveAction, R_ToplevelExec with direct Rf_eval / Rf_error /
 * Rf_jump_to_toplevel outside R_tryEval, R_SaveGlobalEnvToFile /
 * R_RestoreGlobalEnvFromFile, R_SaveGlobalEnv / R_RestoreGlobalEnv,
 * R_DirtyImage, R_GUIType, R_NamespaceRegistry, and eventloop's
 * addInputHandler / getSelectedHandler / removeInputHandler. */
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>
#define R_INTERFACE_PTRS 1
#include <R.h>
#include <Rinternals.h>
#include <Rembedded.h>
#include <Rinterface.h>
#include <R_ext/RStartup.h>
#include <R_ext/Parse.h>
#include <R_ext/eventloop.h>

#ifndef R_NamespaceRegistry
extern SEXP R_NamespaceRegistry;
#endif
extern SA_TYPE RestoreAction;
extern InputHandler *getSelectedHandler(InputHandler *handlers, fd_set *readMask);

static void run_direct_stop(void *unused)
{
    (void)unused;
    ParseStatus st;
    SEXP ex = PROTECT(R_ParseVector(PROTECT(Rf_mkString("stop('outside tryEval')")), -1, &st, R_NilValue));
    Rf_eval(VECTOR_ELT(ex, 0), R_GlobalEnv);
    UNPROTECT(2);
}

static void run_direct_c_error(void *unused)
{
    (void)unused;
    Rf_error("direct c error outside tryEval");
}

static void run_direct_jump(void *unused)
{
    (void)unused;
    Rf_jump_to_toplevel();
}

static void run_eval_print(void *code_ptr)
{
    const char *code = (const char *)code_ptr;
    ParseStatus st;
    SEXP ex = PROTECT(R_ParseVector(PROTECT(Rf_mkString(code)), -1, &st, R_NilValue));
    for (R_xlen_t j = 0; j < XLENGTH(ex); j++) {
        SEXP v = PROTECT(Rf_eval(VECTOR_ELT(ex, j), R_GlobalEnv));
        Rf_PrintValue(v);
        UNPROTECT(1);
    }
    UNPROTECT(2);
}

static void dummy_handler(void *data) { (void)data; }

int main(void)
{
    R_setStartTime();

    /* Exercise R_common_command_line on a synthetic argv */
    structRstart rp;
    R_DefParams(&rp);
    char arg0[] = "R", arg1[] = "--vanilla", arg2[] = "--silent",
         arg3[] = "--min-vsize=80M", arg4[] = "--max-ppsize=60000",
         arg5[] = "--args", arg6[] = "extra";
    char *av[] = {arg0, arg1, arg2, arg3, arg4, arg5, arg6};
    int ac = 7;
    R_common_command_line(&ac, av, &rp);
    printf("ccl: ac=%d av1=%s av2=%s quiet=%d save=%d restore=%d site=%d init=%d noenv=%d hist=%d vsize=%lu ppsize=%lu\n",
           ac, ac > 1 ? av[1] : "", ac > 2 ? av[2] : "", rp.R_Quiet, (int)rp.SaveAction, (int)rp.RestoreAction,
           rp.LoadSiteFile, rp.LoadInitFile, (int)rp.NoRenviron, R_RestoreHistory,
           (unsigned long)rp.vsize, (unsigned long)rp.ppsize);
    fflush(stdout);

    char *rargv[] = {"R", "--silent", "--no-save"};
    Rf_initialize_R(3, rargv);
    R_Interactive = 1;
    R_setupHistory();
    printf("history: file=%s size=%d gui_nonnull=%d\n",
           R_HistoryFile ? R_HistoryFile : "(null)", R_HistorySize, R_GUIType != NULL);

    SA_TYPE old_sa = R_SetSaveAction(SA_NOSAVE);
    printf("save_action: old=%d now=%d\n", (int)old_sa, (int)R_GetSaveAction());
    fflush(stdout);

    setup_Rmainloop();

    printf("dirty_after_boot=%d ns_is_env=%d\n",
           R_DirtyImage != 0, TYPEOF(R_NamespaceRegistry) == ENVSXP);
    R_DirtyImage = 0;
    R_ToplevelExec(run_eval_print, (void *)"dirty_probe <- 1L");
    printf("dirty_after_assign=%d\n", R_DirtyImage != 0);
    fflush(stdout);

    /* Errors outside R_tryEval caught by R_ToplevelExec */
    printf("direct_stop=%d\n", (int)R_ToplevelExec(run_direct_stop, NULL));
    printf("direct_c_err=%d\n", (int)R_ToplevelExec(run_direct_c_error, NULL));
    printf("direct_jump=%d\n", (int)R_ToplevelExec(run_direct_jump, NULL));
    printf("after_errors=%d\n", (int)R_ToplevelExec(run_eval_print, (void *)"10L + 32L"));
    fflush(stdout);

    /* R_SaveGlobalEnvToFile / R_RestoreGlobalEnvFromFile */
    R_ToplevelExec(run_eval_print, (void *)"saved_val <- 777L; saved_val");
    R_SaveGlobalEnvToFile("custom.RData");
    R_ToplevelExec(run_eval_print, (void *)"rm(saved_val); exists('saved_val')");
    R_RestoreGlobalEnvFromFile("custom.RData", 1);
    R_ToplevelExec(run_eval_print, (void *)"saved_val");

    /* R_SaveGlobalEnv / R_RestoreGlobalEnv */
    RestoreAction = SA_RESTORE;
    R_ToplevelExec(run_eval_print, (void *)"saved_val <- 888L; saved_val");
    R_SaveGlobalEnv();
    R_ToplevelExec(run_eval_print, (void *)"rm(saved_val); exists('saved_val')");
    R_RestoreGlobalEnv();
    R_ToplevelExec(run_eval_print, (void *)"saved_val");

    /* eventloop: addInputHandler / getSelectedHandler / removeInputHandler */
    int fds[2];
    if (pipe(fds) == 0) {
        InputHandler *ih = addInputHandler(R_InputHandlers, fds[0], dummy_handler, 99);
        fd_set mask;
        FD_ZERO(&mask);
        FD_SET(fds[0], &mask);
        InputHandler *sel = getSelectedHandler(R_InputHandlers, &mask);
        printf("selected_match=%d removed=%d\n",
               sel == ih, removeInputHandler(&R_InputHandlers, ih));
        close(fds[0]);
        close(fds[1]);
    }
    fflush(stdout);

    Rf_endEmbeddedR(0);
    return 0;
}
