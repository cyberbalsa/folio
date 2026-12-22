/*
 * Folio memfd + AF_UNIX IPC surface handler for libnsfb.
 *
 * Framebuffer layout: 32bpp RGBX8888 little-endian (R=byte0, G=byte1,
 * B=byte2, X=byte3) which maps directly to NSFB_FMT_ABGR8888 on little-endian
 * ARM via _nsfb_32bpp_xbgr8888_plotters.
 */

#include <errno.h>
#include <poll.h>
#include <stdbool.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <unistd.h>

#include "libnsfb.h"
#include "libnsfb_event.h"
#include "libnsfb_folio.h"
#include "libnsfb_plot.h"

#include "nsfb.h"
#include "plot.h"
#include "surface.h"

#define UNUSED(x) ((void)(x))

#define FOLIO_EVENT_QUEUE_CAP 16

struct folio_surface_priv {
    int fb_fd;
    uint8_t *map_ptr;
    size_t map_size;
    bool is_mmap;
};

static int g_ipc_fd = -1;
static bool g_ipc_inited = false;
static folio_cmd_handler_t g_cmd_handler = NULL;
static void *g_cmd_ctx = NULL;

static nsfb_event_t g_evq[FOLIO_EVENT_QUEUE_CAP];
static unsigned int g_evq_head = 0;
static unsigned int g_evq_tail = 0;

static uint8_t g_rx_buf[FOLIO_IPC_MAX_PAYLOAD + 1];

static bool
evq_push(const nsfb_event_t *ev)
{
    unsigned int next = (g_evq_tail + 1U) % FOLIO_EVENT_QUEUE_CAP;
    if (next == g_evq_head) {
        return false;
    }
    g_evq[g_evq_tail] = *ev;
    g_evq_tail = next;
    return true;
}

static bool
evq_pop(nsfb_event_t *ev)
{
    if (g_evq_head == g_evq_tail) {
        return false;
    }
    *ev = g_evq[g_evq_head];
    g_evq_head = (g_evq_head + 1U) % FOLIO_EVENT_QUEUE_CAP;
    return true;
}

bool
folio_ipc_has_pending_events(void)
{
    return g_evq_head != g_evq_tail;
}

static int
parse_env_fd(const char *name)
{
    const char *val = getenv(name);
    char *end = NULL;
    long fd;

    if (val == NULL || val[0] == '\0') {
        return -1;
    }

    errno = 0;
    fd = strtol(val, &end, 10);
    if (errno != 0 || end == val || *end != '\0' || fd < 0 || fd > 1048576) {
        return -1;
    }

    return (int)fd;
}

void
folio_ipc_init_from_env(void)
{
    if (g_ipc_inited) {
        return;
    }
    g_ipc_inited = true;
    g_ipc_fd = parse_env_fd("FOLIO_IPC_FD");
}

int
folio_ipc_get_fd(void)
{
    folio_ipc_init_from_env();
    return g_ipc_fd;
}

void
folio_ipc_set_cmd_handler(folio_cmd_handler_t cb, void *ctx)
{
    g_cmd_handler = cb;
    g_cmd_ctx = ctx;
}

static int
ipc_write_all(int fd, const void *buf, size_t len)
{
    const uint8_t *p = (const uint8_t *)buf;
    size_t rem = len;

    while (rem > 0) {
        ssize_t n;
#ifdef MSG_NOSIGNAL
        n = send(fd, p, rem, MSG_NOSIGNAL);
        if (n < 0 && errno == ENOTSOCK) {
            n = write(fd, p, rem);
        }
#else
        n = write(fd, p, rem);
#endif
        if (n > 0) {
            p += (size_t)n;
            rem -= (size_t)n;
            continue;
        }
        if (n < 0 && errno == EINTR) {
            continue;
        }
        if (n < 0 && (errno == EAGAIN || errno == EWOULDBLOCK)) {
            struct pollfd pfd;
            pfd.fd = fd;
            pfd.events = POLLOUT;
            pfd.revents = 0;
            if (poll(&pfd, 1, 5000) <= 0) {
                return -1;
            }
            continue;
        }
        return -1;
    }
    return 0;
}

/* Returns 1 on full read, 0 on clean EOF, -1 on error */
static int
ipc_read_exact(int fd, void *buf, size_t len)
{
    uint8_t *p = (uint8_t *)buf;
    size_t rem = len;

    while (rem > 0) {
        ssize_t n = read(fd, p, rem);
        if (n > 0) {
            p += (size_t)n;
            rem -= (size_t)n;
            continue;
        }
        if (n == 0) {
            return 0;
        }
        if (errno == EINTR) {
            continue;
        }
        if (errno == EAGAIN || errno == EWOULDBLOCK) {
            struct pollfd pfd;
            pfd.fd = fd;
            pfd.events = POLLIN;
            pfd.revents = 0;
            int rc = poll(&pfd, 1, 5000);
            if (rc <= 0) {
                return -1;
            }
            continue;
        }
        return -1;
    }
    return 1;
}

int
folio_ipc_send(uint8_t type,
               uint8_t flags,
               int32_t a,
               int32_t b,
               const void *payload,
               uint32_t len)
{
    struct folio_ipc_hdr hdr;

    folio_ipc_init_from_env();
    if (g_ipc_fd < 0) {
        return 0;
    }

    if (payload == NULL) {
        len = 0;
    } else if (len > FOLIO_IPC_MAX_PAYLOAD) {
        len = FOLIO_IPC_MAX_PAYLOAD;
    }

    hdr.type = type;
    hdr.flags = flags;
    hdr.reserved = 0;
    hdr.a = a;
    hdr.b = b;
    hdr.len = len;

    if (ipc_write_all(g_ipc_fd, &hdr, sizeof(hdr)) != 0) {
        return -1;
    }
    if (len > 0) {
        if (ipc_write_all(g_ipc_fd, payload, len) != 0) {
            return -1;
        }
    }
    return 0;
}

static int
folio_defaults(nsfb_t *nsfb)
{
    nsfb->width = FOLIO_FB_DEFAULT_WIDTH;
    nsfb->height = FOLIO_FB_DEFAULT_HEIGHT;
    nsfb->format = NSFB_FMT_ABGR8888;
    select_plotters(nsfb);
    return 0;
}

static int
folio_initialise(nsfb_t *nsfb)
{
    struct folio_surface_priv *priv;
    int fb_fd;
    size_t required;

    folio_ipc_init_from_env();

    priv = calloc(1, sizeof(*priv));
    if (priv == NULL) {
        return -1;
    }
    priv->fb_fd = -1;

    if (nsfb->width <= 0) {
        nsfb->width = FOLIO_FB_DEFAULT_WIDTH;
    }
    if (nsfb->height <= 0) {
        nsfb->height = FOLIO_FB_DEFAULT_HEIGHT;
    }
    if (nsfb->width > FOLIO_FB_MAX_WIDTH) {
        nsfb->width = FOLIO_FB_MAX_WIDTH;
    }
    if (nsfb->height > FOLIO_FB_MAX_HEIGHT) {
        nsfb->height = FOLIO_FB_MAX_HEIGHT;
    }

    nsfb->format = NSFB_FMT_ABGR8888;
    if (!select_plotters(nsfb)) {
        free(priv);
        return -1;
    }

    required = (size_t)nsfb->width * (size_t)nsfb->height * 4U;
    fb_fd = parse_env_fd("FOLIO_FB_FD");
    if (fb_fd >= 0) {
        struct stat st;
        void *mapped;

        if (fstat(fb_fd, &st) != 0 || st.st_size < 0 ||
            (size_t)st.st_size < required) {
            fprintf(stderr, "netsurf-folio: FOLIO_FB_FD size too small\n");
            free(priv);
            return -1;
        }

        mapped = mmap(NULL, (size_t)st.st_size, PROT_READ | PROT_WRITE,
                      MAP_SHARED, fb_fd, 0);
        if (mapped == MAP_FAILED) {
            fprintf(stderr, "netsurf-folio: mmap(FOLIO_FB_FD) failed: %s\n",
                    strerror(errno));
            free(priv);
            return -1;
        }

        priv->fb_fd = fb_fd;
        priv->map_ptr = (uint8_t *)mapped;
        priv->map_size = (size_t)st.st_size;
        priv->is_mmap = true;
    } else {
        size_t alloc_size = (size_t)FOLIO_FB_MAX_WIDTH *
                            (size_t)FOLIO_FB_MAX_HEIGHT * 4U;
        priv->map_ptr = calloc(1, alloc_size);
        if (priv->map_ptr == NULL) {
            free(priv);
            return -1;
        }
        priv->map_size = alloc_size;
        priv->is_mmap = false;
    }

    nsfb->surface_priv = priv;
    nsfb->ptr = priv->map_ptr;
    nsfb->linelen = nsfb->width * 4;

    return 0;
}

static int
folio_set_geometry(nsfb_t *nsfb, int width, int height, enum nsfb_format_e format)
{
    struct folio_surface_priv *priv = (struct folio_surface_priv *)nsfb->surface_priv;
    int new_w = (width > 0) ? width : nsfb->width;
    int new_h = (height > 0) ? height : nsfb->height;
    size_t required;

    UNUSED(format);

    if (new_w > FOLIO_FB_MAX_WIDTH) {
        new_w = FOLIO_FB_MAX_WIDTH;
    }
    if (new_h > FOLIO_FB_MAX_HEIGHT) {
        new_h = FOLIO_FB_MAX_HEIGHT;
    }
    if (new_w <= 0 || new_h <= 0) {
        return -1;
    }

    required = (size_t)new_w * (size_t)new_h * 4U;
    if (priv != NULL && priv->map_size > 0 && required > priv->map_size) {
        return -1;
    }

    nsfb->width = new_w;
    nsfb->height = new_h;
    /* Always force RGBX8888 little-endian (R=byte0, G=byte1, B=byte2, X=byte3) */
    nsfb->format = NSFB_FMT_ABGR8888;
    if (!select_plotters(nsfb)) {
        return -1;
    }
    nsfb->linelen = nsfb->width * 4;

    return 0;
}

static int
folio_finalise(nsfb_t *nsfb)
{
    struct folio_surface_priv *priv = (struct folio_surface_priv *)nsfb->surface_priv;

    if (priv != NULL) {
        if (priv->map_ptr != NULL) {
            if (priv->is_mmap) {
                munmap(priv->map_ptr, priv->map_size);
            } else {
                free(priv->map_ptr);
            }
        }
        free(priv);
        nsfb->surface_priv = NULL;
    }
    nsfb->ptr = NULL;
    return 0;
}

static int
folio_update(nsfb_t *nsfb, nsfb_bbox_t *box)
{
    int x0, y0, x1, y1;
    int w, h;
    int32_t a, b;

    if (box == NULL) {
        x0 = 0;
        y0 = 0;
        x1 = nsfb->width;
        y1 = nsfb->height;
    } else {
        x0 = box->x0;
        y0 = box->y0;
        x1 = box->x1;
        y1 = box->y1;
    }

    if (x0 < 0) x0 = 0;
    if (y0 < 0) y0 = 0;
    if (x1 > nsfb->width) x1 = nsfb->width;
    if (y1 > nsfb->height) y1 = nsfb->height;

    w = x1 - x0;
    h = y1 - y0;
    if (w <= 0 || h <= 0) {
        return 0;
    }

    a = ((int32_t)(x0 & 0xffff) << 16) | (int32_t)(y0 & 0xffff);
    b = ((int32_t)(w & 0xffff) << 16) | (int32_t)(h & 0xffff);
    folio_ipc_send(FOLIO_EVT_FRAME, 0, a, b, NULL, 0);
    return 0;
}

static bool
folio_input(nsfb_t *nsfb, nsfb_event_t *event, int timeout)
{
    struct pollfd pfd;
    struct folio_ipc_hdr hdr;
    int rc;

    UNUSED(nsfb);

    if (evq_pop(event)) {
        return true;
    }

    if (g_ipc_fd < 0) {
        if (timeout > 0) {
            poll(NULL, 0, timeout);
        }
        return false;
    }

    pfd.fd = g_ipc_fd;
    pfd.events = POLLIN;
    pfd.revents = 0;

    rc = poll(&pfd, 1, timeout);
    if (rc <= 0) {
        return false;
    }

    if (pfd.revents & (POLLERR | POLLNVAL)) {
        event->type = NSFB_EVENT_CONTROL;
        event->value.controlcode = NSFB_CONTROL_QUIT;
        return true;
    }

    if (pfd.revents & POLLIN) {
        int r = ipc_read_exact(g_ipc_fd, &hdr, sizeof(hdr));
        if (r <= 0) {
            event->type = NSFB_EVENT_CONTROL;
            event->value.controlcode = NSFB_CONTROL_QUIT;
            return true;
        }

        if (hdr.len > FOLIO_IPC_MAX_PAYLOAD) {
            fprintf(stderr, "netsurf-folio: oversized IPC payload %u\n",
                    (unsigned int)hdr.len);
            event->type = NSFB_EVENT_CONTROL;
            event->value.controlcode = NSFB_CONTROL_QUIT;
            return true;
        }

        if (hdr.len > 0) {
            r = ipc_read_exact(g_ipc_fd, g_rx_buf, hdr.len);
            if (r <= 0) {
                event->type = NSFB_EVENT_CONTROL;
                event->value.controlcode = NSFB_CONTROL_QUIT;
                return true;
            }
        }
        g_rx_buf[hdr.len] = '\0';

        switch (hdr.type) {
        case FOLIO_CMD_QUIT:
            event->type = NSFB_EVENT_CONTROL;
            event->value.controlcode = NSFB_CONTROL_QUIT;
            return true;

        case FOLIO_CMD_RESIZE: {
            int rw = hdr.a;
            int rh = hdr.b;
            if (rw < 300) rw = 300;
            if (rh < 200) rh = 200;
            if (rw > FOLIO_FB_MAX_WIDTH) rw = FOLIO_FB_MAX_WIDTH;
            if (rh > FOLIO_FB_MAX_HEIGHT) rh = FOLIO_FB_MAX_HEIGHT;
            event->type = NSFB_EVENT_RESIZE;
            event->value.resize.w = rw;
            event->value.resize.h = rh;
            return true;
        }

        case FOLIO_CMD_TAP: {
            nsfb_event_t ev;
            if (g_cmd_handler != NULL) {
                g_cmd_handler(hdr.type, hdr.flags, hdr.a, hdr.b,
                              g_rx_buf, hdr.len, g_cmd_ctx);
            }
            memset(&ev, 0, sizeof(ev));
            ev.type = NSFB_EVENT_MOVE_ABSOLUTE;
            ev.value.vector.x = hdr.a;
            ev.value.vector.y = hdr.b;
            evq_push(&ev);

            memset(&ev, 0, sizeof(ev));
            ev.type = NSFB_EVENT_KEY_DOWN;
            ev.value.keycode = NSFB_KEY_MOUSE_1;
            evq_push(&ev);

            memset(&ev, 0, sizeof(ev));
            ev.type = NSFB_EVENT_KEY_UP;
            ev.value.keycode = NSFB_KEY_MOUSE_1;
            evq_push(&ev);

            return evq_pop(event);
        }

        default:
            if (g_cmd_handler != NULL) {
                g_cmd_handler(hdr.type, hdr.flags, hdr.a, hdr.b,
                              g_rx_buf, hdr.len, g_cmd_ctx);
            }
            return false;
        }
    }

    if (pfd.revents & POLLHUP) {
        event->type = NSFB_EVENT_CONTROL;
        event->value.controlcode = NSFB_CONTROL_QUIT;
        return true;
    }

    return false;
}

static const nsfb_surface_rtns_t folio_rtns = {
    .defaults = folio_defaults,
    .initialise = folio_initialise,
    .finalise = folio_finalise,
    .input = folio_input,
    .geometry = folio_set_geometry,
    .update = folio_update,
};

NSFB_SURFACE_DEF(folio, NSFB_SURFACE_FOLIO, &folio_rtns)
