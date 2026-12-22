/*
 * In-process ARM EABI Seccomp-BPF filter for netsurf-folio.
 *
 * Installed at the start of main() (after dynamic linker finishes execve,
 * before opening any URL or network socket).
 */

#include <errno.h>
#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/prctl.h>
#include <sys/socket.h>
#include <sys/syscall.h>
#include <unistd.h>

#include <linux/audit.h>
#include <linux/filter.h>
#include <linux/seccomp.h>

#include <libnsfb_folio.h>

#include "framebuffer/folio_sandbox.h"

#ifndef SECCOMP_RET_KILL_PROCESS
#define SECCOMP_RET_KILL_PROCESS 0x80000000U
#endif

#ifndef SECCOMP_RET_KILL_THREAD
#define SECCOMP_RET_KILL_THREAD 0x00000000U
#endif

static int
install_bpf_with_action(uint32_t kill_action, bool offline_mode)
{
    struct sock_filter filter[128];
    size_t n = 0;
    struct sock_fprog prog;

#define EMIT(stmt) do { filter[n++] = (stmt); } while (0)
#define DENY_SC(sc) do { \
    EMIT((struct sock_filter)BPF_JUMP(BPF_JMP | BPF_JEQ | BPF_K, (uint32_t)(sc), 0, 1)); \
    EMIT((struct sock_filter)BPF_STMT(BPF_RET | BPF_K, kill_action)); \
} while (0)

#ifdef __arm__
    /* Verify ARM little-endian EABI architecture */
    EMIT((struct sock_filter)BPF_STMT(BPF_LD | BPF_W | BPF_ABS,
                                      (uint32_t)offsetof(struct seccomp_data, arch)));
    EMIT((struct sock_filter)BPF_JUMP(BPF_JMP | BPF_JEQ | BPF_K,
                                      AUDIT_ARCH_ARM, 1, 0));
    EMIT((struct sock_filter)BPF_STMT(BPF_RET | BPF_K, kill_action));
#endif

    /* Load syscall number */
    EMIT((struct sock_filter)BPF_STMT(BPF_LD | BPF_W | BPF_ABS,
                                      (uint32_t)offsetof(struct seccomp_data, nr)));

    /* Process execution, tracing, namespaces, mounts, kernel modules, privilege changes */
#ifdef __NR_execve
    DENY_SC(__NR_execve);
#endif
#ifdef __NR_execveat
    DENY_SC(__NR_execveat);
#endif
#ifdef __NR_ptrace
    DENY_SC(__NR_ptrace);
#endif
#ifdef __NR_mount
    DENY_SC(__NR_mount);
#endif
#ifdef __NR_umount2
    DENY_SC(__NR_umount2);
#endif
#ifdef __NR_chroot
    DENY_SC(__NR_chroot);
#endif
#ifdef __NR_pivot_root
    DENY_SC(__NR_pivot_root);
#endif
#ifdef __NR_reboot
    DENY_SC(__NR_reboot);
#endif
#ifdef __NR_init_module
    DENY_SC(__NR_init_module);
#endif
#ifdef __NR_finit_module
    DENY_SC(__NR_finit_module);
#endif
#ifdef __NR_delete_module
    DENY_SC(__NR_delete_module);
#endif
#ifdef __NR_kexec_load
    DENY_SC(__NR_kexec_load);
#endif
#ifdef __NR_bpf
    DENY_SC(__NR_bpf);
#endif
#ifdef __NR_perf_event_open
    DENY_SC(__NR_perf_event_open);
#endif
#ifdef __NR_keyctl
    DENY_SC(__NR_keyctl);
#endif
#ifdef __NR_add_key
    DENY_SC(__NR_add_key);
#endif
#ifdef __NR_request_key
    DENY_SC(__NR_request_key);
#endif
#ifdef __NR_setuid
    DENY_SC(__NR_setuid);
#endif
#ifdef __NR_setuid32
    DENY_SC(__NR_setuid32);
#endif
#ifdef __NR_setgid
    DENY_SC(__NR_setgid);
#endif
#ifdef __NR_setgid32
    DENY_SC(__NR_setgid32);
#endif
#ifdef __NR_setresuid
    DENY_SC(__NR_setresuid);
#endif
#ifdef __NR_setresuid32
    DENY_SC(__NR_setresuid32);
#endif
#ifdef __NR_setresgid
    DENY_SC(__NR_setresgid);
#endif
#ifdef __NR_setresgid32
    DENY_SC(__NR_setresgid32);
#endif
#ifdef __NR_unshare
    DENY_SC(__NR_unshare);
#endif
#ifdef __NR_setns
    DENY_SC(__NR_setns);
#endif
#ifdef __NR_io_uring_setup
    DENY_SC(__NR_io_uring_setup);
#endif
#ifdef __NR_process_vm_readv
    DENY_SC(__NR_process_vm_readv);
#endif
#ifdef __NR_process_vm_writev
    DENY_SC(__NR_process_vm_writev);
#endif
#ifdef __NR_acct
    DENY_SC(__NR_acct);
#endif
#ifdef __NR_swapon
    DENY_SC(__NR_swapon);
#endif
#ifdef __NR_swapoff
    DENY_SC(__NR_swapoff);
#endif
#ifdef __NR_sethostname
    DENY_SC(__NR_sethostname);
#endif
#ifdef __NR_setdomainname
    DENY_SC(__NR_setdomainname);
#endif
#ifdef __NR_open_by_handle_at
    DENY_SC(__NR_open_by_handle_at);
#endif

#ifdef __NR_socket
    if (offline_mode) {
        /* Offline EPUB reader mode: deny AF_INET & AF_INET6 with EACCES, allow only AF_UNIX (no SOCK_RAW) */
        EMIT((struct sock_filter)BPF_JUMP(BPF_JMP | BPF_JEQ | BPF_K,
                                          (uint32_t)__NR_socket, 0, 11));
        EMIT((struct sock_filter)BPF_STMT(BPF_LD | BPF_W | BPF_ABS,
                                          (uint32_t)offsetof(struct seccomp_data, args[0])));
        EMIT((struct sock_filter)BPF_JUMP(BPF_JMP | BPF_JEQ | BPF_K, AF_UNIX,  4, 0));
        EMIT((struct sock_filter)BPF_JUMP(BPF_JMP | BPF_JEQ | BPF_K, AF_INET,  1, 0));
        EMIT((struct sock_filter)BPF_JUMP(BPF_JMP | BPF_JEQ | BPF_K, AF_INET6, 0, 1));
        EMIT((struct sock_filter)BPF_STMT(BPF_RET | BPF_K,
                                          SECCOMP_RET_ERRNO | (EACCES & SECCOMP_RET_DATA)));
        EMIT((struct sock_filter)BPF_STMT(BPF_RET | BPF_K,
                                          SECCOMP_RET_ERRNO | (EPERM & SECCOMP_RET_DATA)));
        EMIT((struct sock_filter)BPF_STMT(BPF_LD | BPF_W | BPF_ABS,
                                          (uint32_t)offsetof(struct seccomp_data, args[1])));
        EMIT((struct sock_filter)BPF_STMT(BPF_ALU | BPF_AND | BPF_K, 0x0f));
        EMIT((struct sock_filter)BPF_JUMP(BPF_JMP | BPF_JEQ | BPF_K, SOCK_RAW, 0, 1));
        EMIT((struct sock_filter)BPF_STMT(BPF_RET | BPF_K,
                                          SECCOMP_RET_ERRNO | (EPERM & SECCOMP_RET_DATA)));
        EMIT((struct sock_filter)BPF_STMT(BPF_RET | BPF_K, SECCOMP_RET_ALLOW));
    } else {
        /* Web browser mode: allow only AF_UNIX, AF_INET, AF_INET6; deny SOCK_RAW & AF_PACKET */
        EMIT((struct sock_filter)BPF_JUMP(BPF_JMP | BPF_JEQ | BPF_K,
                                          (uint32_t)__NR_socket, 0, 10));
        EMIT((struct sock_filter)BPF_STMT(BPF_LD | BPF_W | BPF_ABS,
                                          (uint32_t)offsetof(struct seccomp_data, args[0])));
        EMIT((struct sock_filter)BPF_JUMP(BPF_JMP | BPF_JEQ | BPF_K, AF_UNIX,  3, 0));
        EMIT((struct sock_filter)BPF_JUMP(BPF_JMP | BPF_JEQ | BPF_K, AF_INET,  2, 0));
        EMIT((struct sock_filter)BPF_JUMP(BPF_JMP | BPF_JEQ | BPF_K, AF_INET6, 1, 0));
        EMIT((struct sock_filter)BPF_STMT(BPF_RET | BPF_K,
                                          SECCOMP_RET_ERRNO | (EPERM & SECCOMP_RET_DATA)));
        EMIT((struct sock_filter)BPF_STMT(BPF_LD | BPF_W | BPF_ABS,
                                          (uint32_t)offsetof(struct seccomp_data, args[1])));
        EMIT((struct sock_filter)BPF_STMT(BPF_ALU | BPF_AND | BPF_K, 0x0f));
        EMIT((struct sock_filter)BPF_JUMP(BPF_JMP | BPF_JEQ | BPF_K, SOCK_RAW, 0, 1));
        EMIT((struct sock_filter)BPF_STMT(BPF_RET | BPF_K,
                                          SECCOMP_RET_ERRNO | (EPERM & SECCOMP_RET_DATA)));
        EMIT((struct sock_filter)BPF_STMT(BPF_RET | BPF_K, SECCOMP_RET_ALLOW));
    }
#endif

    /* Default allow */
    EMIT((struct sock_filter)BPF_STMT(BPF_RET | BPF_K, SECCOMP_RET_ALLOW));

#undef DENY_SC
#undef EMIT

    prog.len = (unsigned short)n;
    prog.filter = filter;

    return prctl(PR_SET_SECCOMP, SECCOMP_MODE_FILTER, &prog);
}

int32_t
folio_install_seccomp(void)
{
    int32_t mask = 0;
    int seccomp_ok = 0;
    const char *env_offline = getenv("FOLIO_OFFLINE");
    bool offline_mode = (env_offline != NULL && strcmp(env_offline, "1") == 0);

    if (prctl(PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) != 0) {
        fprintf(stderr, "netsurf-folio: PR_SET_NO_NEW_PRIVS failed: %s\n",
                strerror(errno));
    }

    if (install_bpf_with_action(SECCOMP_RET_KILL_PROCESS, offline_mode) == 0) {
        seccomp_ok = 1;
    } else if (errno == EINVAL &&
               install_bpf_with_action(SECCOMP_RET_KILL_THREAD, offline_mode) == 0) {
        seccomp_ok = 1;
    } else {
        fprintf(stderr, "netsurf-folio: seccomp filter failed: %s\n",
                strerror(errno));
    }

    if (seccomp_ok) {
        mask |= FOLIO_SANDBOX_SECCOMP;
    }
    if (getuid() != 0 && geteuid() != 0) {
        mask |= FOLIO_SANDBOX_NON_ROOT;
    }
    if (getpid() <= 2) {
        mask |= FOLIO_SANDBOX_PID_NS;
    }

    return mask;
}
