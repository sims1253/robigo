/* ---- R_ext/eventloop.h: input handlers (unix/sys-std.c, unix/sys-unix.c) ---- */

#include <stddef.h>
#include <stdint.h>
#include <stdio.h>
#include <signal.h>
#include <setjmp.h>
#ifndef _WIN32
#include <sys/select.h>
#include <sys/time.h>
#else
#ifndef FD_SETSIZE
#define FD_SETSIZE 64
#endif
typedef struct {
    unsigned int fd_count;
    uintptr_t fd_array[FD_SETSIZE];
} robigo_win_fd_set;
struct robigo_win_timeval {
    long tv_sec;
    long tv_usec;
};
#endif

typedef void (*InputHandlerProc)(void *userData);
typedef struct _InputHandler {
    int activity;
    int fileDescriptor;
    InputHandlerProc handler;
    struct _InputHandler *next;
    int active;
    void *userData;
} InputHandler;

extern void Rf_error(const char *, ...);
extern void Rf_onintr(void);
extern void *R_chk_calloc(size_t, size_t);
extern void R_chk_free(void *);
extern int R_interrupts_pending;
extern int R_interrupts_suspended;

/* R: include/R_ext/eventloop.h (the activity constants) */
#define XActivity 1
#define StdinActivity 2
static InputHandler BasicInputHandler = {StdinActivity, -1, NULL, NULL, 0, NULL};
InputHandler *R_InputHandlers = &BasicInputHandler;

static void nop(void) {}
void (*R_PolledEvents)(void) = nop;
int R_wait_usec = 0; /* 0 means no timeout */
void (*Rg_PolledEvents)(void) = nop;
int Rg_wait_usec = 0;

/* Internal bridge helpers for robigo-libr/src/embed.c (hidden by version script). */
int robigo_rtapi_input_handlers_beyond_stdin(void)
{
    for (InputHandler *h = R_InputHandlers; h != NULL; h = h->next)
        if (h != &BasicInputHandler)
            return 1;
    return 0;
}

int robigo_rtapi_polled_events_is_set(void)
{
    return R_PolledEvents != NULL && R_PolledEvents != nop;
}

/* R: unix/sys-std.c:addInputHandler */
InputHandler *addInputHandler(InputHandler *handlers, int fd, InputHandlerProc handler, int activity)
{
    InputHandler *input, *tmp;
    /* (GNU R allocates the node first, so its error leaks the node: the
     * check comes first here, with the same error) */
    if (fd >= FD_SETSIZE)
        Rf_error("file descriptor is too large for select()");
    input = R_chk_calloc(1, sizeof(InputHandler));

    input->activity = activity;
    input->fileDescriptor = fd;
    input->handler = handler;

    tmp = handlers;

    if (handlers == NULL) {
        R_InputHandlers = input;
        return (input);
    }

    /* Go to the end of the list to append the new one.  */
    while (tmp->next != NULL)
        tmp = tmp->next;
    tmp->next = input;

    return (input);
}

/* R: unix/sys-std.c:removeInputHandler */
int removeInputHandler(InputHandler **handlers, InputHandler *it)
{
    InputHandler *tmp;

    if (it == NULL) return (0);

    if (*handlers == it) {
        *handlers = (*handlers)->next;
        if (it != &BasicInputHandler)
            R_chk_free(it);
        return (1);
    }

    tmp = *handlers;

    while (tmp) {
        if (tmp->next == it) {
            tmp->next = it->next;
            if (it != &BasicInputHandler)
                R_chk_free(it);
            return (1);
        }
        tmp = tmp->next;
    }

    return (0);
}

/* R: unix/sys-std.c:getInputHandler */
InputHandler *getInputHandler(InputHandler *handlers, int fd)
{
    InputHandler *tmp;
    tmp = handlers;

    while (tmp != NULL) {
        if (tmp->fileDescriptor == fd)
            return (tmp);
        tmp = tmp->next;
    }

    return (tmp);
}

#ifndef _WIN32
static sigjmp_buf seljmpbuf;
static void (*oldSigintHandler)(int) = SIG_DFL;
typedef void (*sel_intr_handler_t)(void);

__attribute__((noreturn)) static void handleSelectInterrupt(int dummy)
{
    (void)dummy;
    signal(SIGINT, oldSigintHandler);
    siglongjmp(seljmpbuf, 1);
}

/* R: main/times.c:currentTime (wall-clock seconds) */
static double currentTime(void)
{
    struct timeval tv;
    gettimeofday(&tv, NULL); /* inputs: elapsed time for R_SelectEx SIGINT timeout retry, no start input */
    return (double)tv.tv_sec + 1e-6 * (double)tv.tv_usec;
}

/* R_SelectEx: select() that a SIGINT breaks out of, calling `intr`
 * (onintr by default) and retrying with what is left of the timeout.
 * R: unix/sys-std.c:R_SelectEx */
int R_SelectEx(int n, fd_set *readfds, fd_set *writefds, fd_set *exceptfds, struct timeval *timeout,
               void (*intr)(void))
{
    /* n is maxfd + 1, so n == FD_SETSIZE (maxfd == FD_SETSIZE - 1) is valid. */
    if (n > FD_SETSIZE)
        Rf_error("file descriptor is too large for select()");

    if (timeout != NULL && timeout->tv_sec == 0 && timeout->tv_usec == 0)
        return select(n, readfds, writefds, exceptfds, timeout);
    else {
        volatile sel_intr_handler_t myintr = intr != NULL ? intr : Rf_onintr;
        volatile int old_interrupts_suspended = R_interrupts_suspended;
        volatile double base_time = currentTime();
        struct timeval tm;
        if (timeout != NULL)
            tm = *timeout;
    retry:
        if (sigsetjmp(seljmpbuf, 1)) {
            myintr();

            if (timeout != NULL) {
                double new_time = currentTime();
                double elapsed = new_time - base_time;
                base_time = new_time;
                time_t elapsed_sec = (time_t)elapsed;
                if (tm.tv_sec > elapsed_sec)
                    tm.tv_sec -= elapsed_sec;
                else
                    tm.tv_sec = 0;
                *timeout = tm;
            }

            goto retry;
        } else {
            int val;
            R_interrupts_suspended = 0;
            if (R_interrupts_pending)
                myintr();
            oldSigintHandler = signal(SIGINT, handleSelectInterrupt);
            val = select(n, readfds, writefds, exceptfds, timeout);
            signal(SIGINT, oldSigintHandler);
            R_interrupts_suspended = old_interrupts_suspended;
            return val;
        }
    }
}

/* R: unix/sys-std.c:setSelectMask */
static int setSelectMask(InputHandler *handlers, fd_set *readMask)
{
    int maxfd = -1;
    InputHandler *tmp = handlers;
    FD_ZERO(readMask);

    /* If we are dealing with BasicInputHandler always put stdin */
    if (handlers == &BasicInputHandler) {
        handlers->fileDescriptor = fileno(stdin);
        if (handlers->fileDescriptor >= FD_SETSIZE)
            Rf_error("file descriptor is too large for select()");
    }

    while (tmp) {
        if (tmp->fileDescriptor >= 0 && tmp->fileDescriptor < FD_SETSIZE) {
            FD_SET(tmp->fileDescriptor, readMask);
            maxfd = maxfd < tmp->fileDescriptor ? tmp->fileDescriptor : maxfd;
        }
        tmp = tmp->next;
    }

    return (maxfd);
}

/* R: unix/sys-std.c:R_checkActivityEx, R_checkActivity */
static fd_set *R_checkActivityEx(int usec, int ignore_stdin, void (*intr)(void))
{
    int maxfd;
    struct timeval tv;
    static fd_set readMask;

    if (R_interrupts_pending) {
        if (intr != NULL) intr();
        else Rf_onintr();
    }

    tv.tv_sec = usec / 1000000;
    tv.tv_usec = usec % 1000000;
    maxfd = setSelectMask(R_InputHandlers, &readMask);
    if (ignore_stdin) {
        int stdin_fd = fileno(stdin);
        if (stdin_fd >= 0 && stdin_fd < FD_SETSIZE)
            FD_CLR(stdin_fd, &readMask);
    }
    if (R_SelectEx(maxfd + 1, &readMask, NULL, NULL, (usec >= 0) ? &tv : NULL, intr) > 0)
        return (&readMask);
    else
        return (NULL);
}

fd_set *R_checkActivity(int usec, int ignore_stdin)
{
    return R_checkActivityEx(usec, ignore_stdin, NULL);
}

/* R: unix/sys-std.c:R_runHandlers */
void R_runHandlers(InputHandler *handlers, fd_set *readMask)
{
    InputHandler *tmp = handlers, *next;

    if (readMask == NULL) {
        Rg_PolledEvents();
        R_PolledEvents();
    } else
        while (tmp) {
            /* Do this way as the handler function might call
               removeInputHandlers */
            next = tmp->next;
            if (tmp->fileDescriptor >= 0 && tmp->fileDescriptor < FD_SETSIZE &&
                FD_ISSET(tmp->fileDescriptor, readMask) && tmp->handler != NULL)
                tmp->handler((void *)tmp->userData);
            tmp = next;
        }
}

/* R: unix/sys-std.c:getSelectedHandler */
InputHandler *getSelectedHandler(InputHandler *handlers, fd_set *readMask)
{
    InputHandler *tmp = handlers;

    if (handlers == &BasicInputHandler && handlers->next)
        tmp = handlers->next;

    while (tmp) {
        if (tmp->fileDescriptor >= 0 && tmp->fileDescriptor < FD_SETSIZE &&
            FD_ISSET(tmp->fileDescriptor, readMask))
            return tmp;
        tmp = tmp->next;
    }
    if (handlers && handlers->fileDescriptor >= 0 && handlers->fileDescriptor < FD_SETSIZE &&
        FD_ISSET(handlers->fileDescriptor, readMask))
        return handlers;

    return NULL;
}
#else
int R_SelectEx(int n, robigo_win_fd_set *readfds, robigo_win_fd_set *writefds, robigo_win_fd_set *exceptfds,
               struct robigo_win_timeval *timeout, void (*intr)(void))
{
    (void)n; (void)readfds; (void)writefds; (void)exceptfds; (void)timeout; (void)intr;
    Rf_error("R_SelectEx is not supported on Windows");
    return -1;
}

robigo_win_fd_set *R_checkActivity(int usec, int ignore_stdin)
{
    (void)usec; (void)ignore_stdin;
    return NULL;
}

void R_runHandlers(InputHandler *handlers, robigo_win_fd_set *readMask)
{
    (void)handlers;
    if (readMask == NULL) {
        Rg_PolledEvents();
        R_PolledEvents();
    }
}

InputHandler *getSelectedHandler(InputHandler *handlers, robigo_win_fd_set *readMask)
{
    (void)handlers; (void)readMask;
    return NULL;
}
#endif

/* R: unix/sys-unix.c:R_setStartTime (robigo-rtcore's TimeLimits::new records
 * the isolate's start time when setup_Rmainloop creates it). */
void R_setStartTime(void) {}
