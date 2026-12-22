/*
 * Folio Browser IPC & memfd framebuffer surface interface for libnsfb.
 *
 * Binary framing over FOLIO_IPC_FD (AF_UNIX SOCK_STREAM, little-endian):
 *   16-byte struct folio_ipc_hdr followed by payload[len] (len <= 65536).
 */

#ifndef _LIBNSFB_FOLIO_H
#define _LIBNSFB_FOLIO_H 1

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

#define FOLIO_IPC_MAX_PAYLOAD 65536U
#define FOLIO_DL_CHUNK_MAX    32768U

#define FOLIO_FB_DEFAULT_WIDTH  758
#define FOLIO_FB_DEFAULT_HEIGHT 856
#define FOLIO_FB_MAX_WIDTH      758
#define FOLIO_FB_MAX_HEIGHT     1024

struct folio_ipc_hdr {
    uint8_t  type;
    uint8_t  flags;
    uint16_t reserved;
    int32_t  a;
    int32_t  b;
    uint32_t len;
};

/* Commands: Parent (folio-browser) -> Engine (netsurf-folio) */
enum folio_cmd_e {
    FOLIO_CMD_NAVIGATE = 1,
    FOLIO_CMD_BACK     = 2,
    FOLIO_CMD_FORWARD  = 3,
    FOLIO_CMD_RELOAD   = 4,
    FOLIO_CMD_STOP     = 5,
    FOLIO_CMD_TAP      = 6,
    FOLIO_CMD_SCROLL   = 7,
    FOLIO_CMD_KEY      = 8,
    FOLIO_CMD_ZOOM     = 9,
    FOLIO_CMD_SET_JS   = 10,
    FOLIO_CMD_RESIZE   = 11,
    FOLIO_CMD_QUIT     = 12,
};

/* Events: Engine (netsurf-folio) -> Parent (folio-browser) */
enum folio_evt_e {
    FOLIO_EVT_FRAME      = 101,
    FOLIO_EVT_URL        = 102,
    FOLIO_EVT_TITLE      = 103,
    FOLIO_EVT_LOADING    = 104,
    FOLIO_EVT_CAN_NAV    = 105,
    FOLIO_EVT_TEXT_INPUT = 106,
    FOLIO_EVT_STATUS     = 107,
    FOLIO_EVT_SANDBOX    = 108,
    FOLIO_EVT_DL_START   = 109,
    FOLIO_EVT_DL_DATA    = 110,
    FOLIO_EVT_DL_DONE    = 111,
};

/* Special key codes for FOLIO_CMD_KEY (hdr.b) */
enum folio_key_special_e {
    FOLIO_KEY_CHAR      = 0,
    FOLIO_KEY_BACKSPACE = 1,
    FOLIO_KEY_RETURN    = 2,
    FOLIO_KEY_TAB       = 3,
    FOLIO_KEY_LEFT      = 4,
    FOLIO_KEY_RIGHT     = 5,
    FOLIO_KEY_UP        = 6,
    FOLIO_KEY_DOWN      = 7,
    FOLIO_KEY_DELETE    = 8,
    FOLIO_KEY_HOME      = 9,
    FOLIO_KEY_END       = 10,
    FOLIO_KEY_ESCAPE    = 11,
};

/* Bitmask flags for FOLIO_EVT_SANDBOX (hdr.a) */
#define FOLIO_SANDBOX_SECCOMP  (1 << 0)
#define FOLIO_SANDBOX_NON_ROOT (1 << 1)
#define FOLIO_SANDBOX_PID_NS   (1 << 2)

typedef void (*folio_cmd_handler_t)(uint8_t type,
                                    uint8_t flags,
                                    int32_t a,
                                    int32_t b,
                                    const uint8_t *payload,
                                    uint32_t len,
                                    void *ctx);

void folio_ipc_init_from_env(void);
int folio_ipc_get_fd(void);
int folio_ipc_send(uint8_t type,
                   uint8_t flags,
                   int32_t a,
                   int32_t b,
                   const void *payload,
                   uint32_t len);
void folio_ipc_set_cmd_handler(folio_cmd_handler_t cb, void *ctx);
bool folio_ipc_has_pending_events(void);

#endif /* _LIBNSFB_FOLIO_H */
