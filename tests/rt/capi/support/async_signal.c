/* C that runs while R code runs, not inside a native call: a signal
 * handler, as processx's SIGCHLD handler (src/unix/sigchld.c) reads the
 * key of a weak reference it preserved, R_WeakRefKey, and tests it with
 * isNull. GNU R's globals are there for it whenever it interrupts R. Here
 * a one-shot interval timer's SIGALRM interrupts R code. The handler only
 * counts and calls the R API; the timer is armed and re-armed from native
 * calls (setitimer is not async-signal-safe). */
#include <R.h>
#include <Rinternals.h>
#include <errno.h>
#include <limits.h>
#include <signal.h>
#include <string.h>
#include <sys/time.h>

static SEXP volatile weak = NULL;
static volatile sig_atomic_t calls = 0, live_keys = 0;
static int shots = 0, installed = 0;
static struct sigaction old_action;

static void on_signal(int sig)
{
    (void) sig;
    calls++;
    if (weak != NULL && !isNull(R_WeakRefKey(weak)))
        live_keys++;
}

static void set_timer(long usec)
{
    struct itimerval it;
    memset(&it, 0, sizeof it);
    it.it_value.tv_usec = usec;
    if (setitimer(ITIMER_REAL, &it, NULL) != 0)
        error("setitimer: %s", strerror(errno));
}

/* one SIGALRM in 10 ms while the handler has runs left, and none pending */
static void rearm(void)
{
    struct itimerval it;
    if (getitimer(ITIMER_REAL, &it) != 0)
        error("getitimer: %s", strerror(errno));
    int pending = it.it_value.tv_sec != 0 || it.it_value.tv_usec != 0;
    if (calls < shots && !pending)
        set_timer(10000);
}

/* preserve a weak reference to `key`, handle SIGALRM */
SEXP rt_signal_install(SEXP key)
{
    if (installed)
        error("rt_signal_install: already installed");
    struct sigaction sa;
    memset(&sa, 0, sizeof sa);
    sa.sa_handler = on_signal;
    sigemptyset(&sa.sa_mask);
    if (sigaction(SIGALRM, &sa, &old_action) != 0)
        error("sigaction: %s", strerror(errno));
    installed = 1;
    SEXP w = R_MakeWeakRef(key, R_NilValue, R_NilValue, FALSE);
    R_PreserveObject(w);
    weak = w;
    return R_NilValue;
}

/* SIGALRM, one at a time, until the handler has run `n` more times;
 * rt_signal_counts arms the next one */
SEXP rt_signal_arm(SEXP n)
{
    int k = asInteger(n);
    if (k == NA_INTEGER || k < 0)
        error("rt_signal_arm: n must be a non-negative integer");
    if (k > INT_MAX - calls)
        error("rt_signal_arm: n is too large");
    shots = calls + k;
    rearm();
    return R_NilValue;
}

/* calls of the handler, and how many found the key alive */
SEXP rt_signal_counts(void)
{
    rearm();
    SEXP out = PROTECT(allocVector(INTSXP, 2));
    INTEGER(out)[0] = calls;
    INTEGER(out)[1] = live_keys;
    UNPROTECT(1);
    return out;
}

SEXP rt_signal_uninstall(void)
{
    if (!installed)
        error("rt_signal_uninstall: not installed");
    /* the state is restored before any error, so the preserve/release
       pairing and the installed guard hold on the failure path too */
    struct itimerval it;
    memset(&it, 0, sizeof it);
    int timer_rc = setitimer(ITIMER_REAL, &it, NULL);
    int timer_errno = errno;
    SEXP w = weak;
    weak = NULL;
    int action_rc = sigaction(SIGALRM, &old_action, NULL);
    int action_errno = errno;
    installed = 0;
    R_ReleaseObject(w);
    if (timer_rc != 0)
        error("setitimer: %s", strerror(timer_errno));
    if (action_rc != 0)
        error("sigaction: %s", strerror(action_errno));
    return R_NilValue;
}
