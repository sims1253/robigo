// LD_PRELOAD getenv logger for the start-inputs cross-check: every
// getenv/secure_getenv name, and each rename (the recorder's boundary
// writes), appended to $GETENVLOG_FILE in call order.
#define _GNU_SOURCE
#include <dlfcn.h>
#include <fcntl.h>
#include <stdio.h>
#include <string.h>
#include <unistd.h>
static int fd = -2;
static char *(*real_getenv)(const char *);
static char *(*real_secure)(const char *);
static int (*real_rename)(const char *, const char *);
static int (*real_setenv)(const char *, const char *, int);
static int (*real_unsetenv)(const char *);
static void logline(const char *a, const char *b) {
    if (fd == -2) {
        if (!real_getenv) real_getenv = dlsym(RTLD_NEXT, "getenv");
        const char *f = real_getenv("GETENVLOG_FILE");
        fd = f ? open(f, O_WRONLY | O_CREAT | O_APPEND | O_CLOEXEC, 0644) : -1;
    }
    if (fd < 0) return;
    char buf[4200];
    int n = snprintf(buf, sizeof buf, "%d %s %s\n", (int)getpid(), a, b ? b : "");
    if (n > 0) write(fd, buf, n < (int)sizeof buf ? n : (int)sizeof buf - 1);
}
char *getenv(const char *name) {
    if (!real_getenv) real_getenv = dlsym(RTLD_NEXT, "getenv");
    if (strcmp(name, "GETENVLOG_FILE")) logline("getenv", name);
    return real_getenv(name);
}
char *secure_getenv(const char *name) {
    if (!real_secure) real_secure = dlsym(RTLD_NEXT, "secure_getenv");
    logline("getenv", name);
    return real_secure(name);
}
int rename(const char *a, const char *b) {
    if (!real_rename) real_rename = dlsym(RTLD_NEXT, "rename");
    logline("rename", b);
    return real_rename(a, b);
}
int setenv(const char *n, const char *v, int o) {
    if (!real_setenv) real_setenv = dlsym(RTLD_NEXT, "setenv");
    logline("setenv", n);
    return real_setenv(n, v, o);
}
int unsetenv(const char *n) {
    if (!real_unsetenv) real_unsetenv = dlsym(RTLD_NEXT, "unsetenv");
    logline("unsetenv", n);
    return real_unsetenv(n);
}
