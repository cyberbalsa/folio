/*
 * In-process ARM EABI Seccomp-BPF filter for netsurf-folio.
 */

#ifndef NETSURF_FB_FOLIO_SANDBOX_H
#define NETSURF_FB_FOLIO_SANDBOX_H

#include <stdint.h>

/**
 * Install NO_NEW_PRIVS and the ARM Seccomp-BPF denylist + socket filter,
 * then return the EVT_SANDBOX bitmask (FOLIO_SANDBOX_*).
 */
int32_t folio_install_seccomp(void);

#endif /* NETSURF_FB_FOLIO_SANDBOX_H */
