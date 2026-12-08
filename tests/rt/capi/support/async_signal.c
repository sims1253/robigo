/* C that runs while R code runs, not inside a native call: a signal
 * handler, as processx's SIGCHLD handler (src/unix/sigchld.c) reads the
 * key of a weak reference it preserved, R_WeakRefKey, and tests it with
 * isNull. GNU R's globals are there for it whenever it interrupts R. Here
 * an interval timer's SIGALRM interrupts R code three times. */
#include <R.h>
#include <Rinternals.h>
#include <signal.h>
#include <string.h>
#include <sys/time.h>

static SEXP weak = NULL;
static volatile sig_atomic_t calls = 0, live_keys = 0, shots = 0;
static struct sigaction old_action;

static void stop_timer(void)
{
    struct itimerval it;
    memset(&it, 0, sizeof it);
    setitimer(ITIMER_REAL, &it, NULL);
}

static void on_signal(int sig)
{
    (void) sig;
    calls++;
    if (weak != NULL && !isNull(R_WeakRefKey(weak)))
        live_keys++;
    if (calls >= shots)
        stop_timer();
}

/* preserve a weak reference to `key`, handle SIGALRM */
SEXP rt_signal_install(SEXP key)
{
    weak = R_MakeWeakRef(key, R_NilValue, R_NilValue, FALSE);
    R_PreserveObject(weak);
    struct sigaction sa;
    memset(&sa, 0, sizeof sa);
    sa.sa_handler = on_signal;
    sigemptyset(&sa.sa_mask);
    sigaction(SIGALRM, &sa, &old_action);
    return R_NilValue;
}

/* SIGALRM every 10 ms until the handler has run `n` more times */
SEXP rt_signal_arm(SEXP n)
{
    shots = calls + asInteger(n);
    struct itimerval it;
    memset(&it, 0, sizeof it);
    it.it_value.tv_usec = 10000;
    it.it_interval.tv_usec = 10000;
    setitimer(ITIMER_REAL, &it, NULL);
    return R_NilValue;
}

/* calls of the handler, and how many found the key alive */
SEXP rt_signal_counts(void)
{
    SEXP out = PROTECT(allocVector(INTSXP, 2));
    INTEGER(out)[0] = calls;
    INTEGER(out)[1] = live_keys;
    UNPROTECT(1);
    return out;
}

SEXP rt_signal_uninstall(void)
{
    stop_timer();
    sigaction(SIGALRM, &old_action, NULL);
    R_ReleaseObject(weak);
    weak = NULL;
    return R_NilValue;
}
