/* Synthetic OOM fixture. No sockets, files, shell, processes or outside
 * resource. Unambiguously fail if the private memory cap does not kill. */
#define _GNU_SOURCE
#include <errno.h>
#include <signal.h>
#include <stddef.h>
#include <sys/mman.h>
#include <time.h>
#include <unistd.h>

int main(void) {
    sigset_t wake;
    struct timespec max_wait = {.tv_sec = 20, .tv_nsec = 0};
    static const char ready[] = "SYNTHETIC_OOM_WORKER_READY\n";
    if (sigemptyset(&wake) || sigaddset(&wake, SIGUSR1) || sigprocmask(SIG_BLOCK, &wake, 0))
        return 40;
    if (write(STDOUT_FILENO, ready, sizeof(ready) - 1) != (ssize_t)(sizeof(ready)-1))
        return 41;
    if (sigtimedwait(&wake, 0, &max_wait) != SIGUSR1)
        return 42;
    const size_t budget = 64u * 1024u * 1024u;
    const long page = sysconf(_SC_PAGESIZE);
    if (page < 1024 || page > 65536 || budget % (size_t)page != 0)
        return 43;
    volatile unsigned char *p = mmap(0, budget, PROT_READ | PROT_WRITE,
                            MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    if ((void *)p == MAP_FAILED)
        return 44;
    for (size_t i = 0; i < budget; i += (size_t)page)
        p[i] = (unsigned char)((i / (size_t)page) | 1u);
    /* If there was no real in-cgroup OOM this never reports success. */
    return 45;
}
