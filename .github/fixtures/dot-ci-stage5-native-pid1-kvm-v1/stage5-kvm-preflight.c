#define _GNU_SOURCE
#include <fcntl.h>
#include <linux/kvm.h>
#include <stdint.h>
#include <stdio.h>
#include <sys/ioctl.h>
#include <sys/mman.h>
#include <sys/stat.h>
#include <unistd.h>

#if !defined(__linux__) || !defined(__x86_64__)
#error x86_64 Linux required
#endif

int main(void)
{
    const size_t page = 4096;
    int k = -1, vm = -1, cpu = -1, rc = 75, n = 0;
    unsigned char *mem = MAP_FAILED;
    struct kvm_run *run = MAP_FAILED;
    struct stat s;
    struct kvm_sregs sr = {0};
    struct kvm_regs regs = { .rip = 0, .rflags = 2 };
    struct kvm_userspace_memory_region slot = { .memory_size = page };

    k = open("/dev/kvm", O_RDWR | O_CLOEXEC | O_NOFOLLOW);
    if (k < 0 || fstat(k, &s) || !S_ISCHR(s.st_mode) ||
        ioctl(k, KVM_GET_API_VERSION, 0) != KVM_API_VERSION)
        goto done;
    vm = ioctl(k, KVM_CREATE_VM, 0);
    if (vm < 0) goto done;
    n = ioctl(k, KVM_CHECK_EXTENSION, KVM_CAP_SET_TSS_ADDR);
    if (n < 0 || (n > 0 && ioctl(vm, KVM_SET_TSS_ADDR, 0xfffbd000UL)))
        goto done;
    mem = mmap(NULL, page, PROT_READ | PROT_WRITE,
               MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    if (mem == MAP_FAILED) goto done;
    mem[0] = 0xf4; /* x86 HLT */
    slot.userspace_addr = (uintptr_t)mem;
    if (ioctl(vm, KVM_SET_USER_MEMORY_REGION, &slot)) goto done;
    cpu = ioctl(vm, KVM_CREATE_VCPU, 0);
    if (cpu < 0) goto done;
    n = ioctl(k, KVM_GET_VCPU_MMAP_SIZE, 0);
    if (n < (int)sizeof(*run) || n > 1048576) goto done;
    run = mmap(NULL, (size_t)n, PROT_READ | PROT_WRITE, MAP_SHARED, cpu, 0);
    if (run == MAP_FAILED || ioctl(cpu, KVM_GET_SREGS, &sr)) goto done;
    sr.cs.base = 0;
    sr.cs.selector = 0;
    if (ioctl(cpu, KVM_SET_SREGS, &sr) || ioctl(cpu, KVM_SET_REGS, &regs) ||
        ioctl(cpu, KVM_RUN, 0) || run->exit_reason != KVM_EXIT_HLT) goto done;
    rc = 0;
done:
    if (run != MAP_FAILED) munmap(run, (size_t)n);
    if (cpu >= 0) close(cpu);
    if (vm >= 0) close(vm);
    if (mem != MAP_FAILED) munmap(mem, page);
    if (k >= 0) close(k);
    puts(rc ? "STAGE5_KVM_HOLD" : "STAGE5_KVM_HLT_OK");
    return rc;
}
