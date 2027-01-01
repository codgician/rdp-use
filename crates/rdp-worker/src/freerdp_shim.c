#include <ctype.h>
#include <winpr/thread.h>
#include <stdarg.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#include <freerdp/addin.h>
#include <freerdp/channels/cliprdr.h>
#include <freerdp/channels/geometry.h>
#include <freerdp/channels/rdpgfx.h>
#include <freerdp/channels/video.h>
#include <freerdp/client/cliprdr.h>
#include <freerdp/crypto/certificate.h>
#include <freerdp/dvc.h>
#include <freerdp/event.h>
#include <freerdp/freerdp.h>
#include <freerdp/client.h>
#include <freerdp/client/channels.h>
#include <freerdp/client/cmdline.h>
#include <freerdp/client/file.h>
#include <freerdp/gdi/gdi.h>
#include <freerdp/input.h>
#include <freerdp/redirection.h>
#include <freerdp/settings.h>
#include <freerdp/update.h>
#include <winpr/crt.h>
#include <winpr/environment.h>
#include <winpr/handle.h>
#include <winpr/stream.h>
#include <winpr/string.h>
#include <winpr/synch.h>
#include <winpr/wlog.h>

#define DVC_CHANNEL_COUNT 3
#define DVC_MAX_FRAME_BYTES (4u * 1024u * 1024u)
#define CLIP_MAX_TEXT_BYTES (512u * 1024u)
/* Text travels only as CF_UNICODETEXT; Windows synthesizes CF_TEXT locally. */
#define CLIP_FORMAT_UNICODETEXT 13u

static const char *const DVC_CHANNEL_NAMES[DVC_CHANNEL_COUNT] = {
    "RdpUse.Control.v1",
    "RdpUse.Maintenance.v1",
    "RdpUse.Tunnel.v1",
};
enum { SHIM_OK, SHIM_CONNECTION_FAILED, SHIM_CERTIFICATE_UNTRUSTED,
       SHIM_INVALID_FRAME, SHIM_DISCONNECTED, SHIM_DVC_NOT_CONNECTED,
       SHIM_DVC_TIMEOUT, SHIM_DVC_ERROR, SHIM_CLIPBOARD_DISABLED, SHIM_CLIPBOARD_ERROR };
enum { RDP_NEG_HYBRID = 2, RDP_NEG_RDSTLS = 4, RDP_NEG_HYBRID_EX = 8, RDP_NEG_RDSAAD = 16 };

typedef struct {
    const char *host, *username, *password, *domain, *pin;
    const char *gateway, *gateway_bearer, *load_balance_info, *aad_target_token, *rdpw_content;
    const char *bootstrap_drive_dir;
    size_t max_frame_bytes;
    uint32_t port, width, height;
    int reduced_effects;
    int clipboard;
    int pin_vouched;
} ConnectOptions;

typedef struct {
    int status;
    uint32_t native_error, width, height;
    char observed_sha256[96];
} ConnectResult;

typedef int (*rdp_shim_token_cb)(void *userdata, const char *scope, const char *req_cnf,
                                 char *out_token, size_t out_len);

typedef struct {
    CRITICAL_SECTION lock;
    CRITICAL_SECTION call_lock;
    HANDLE reply_event;
    IWTSVirtualChannel *channel;
    uint64_t epoch;
    uint8_t *rx_buf;
    size_t rx_len;
    size_t rx_cap;
    uint8_t *reply_buf;
    size_t reply_len;
    BOOL reply_ready;
} DvcSlot;

typedef struct RdpShim RdpShim;

typedef struct {
    IWTSListenerCallback base;
    RdpShim *shim;
    size_t slot_index;
} DvcListener;

typedef struct {
    IWTSPlugin base;
    RdpShim *shim;
    DvcListener listeners[DVC_CHANNEL_COUNT];
} DvcPlugin;

typedef struct {
    IWTSVirtualChannelCallback base;
    DvcSlot *slot;
    IWTSVirtualChannel *channel;
} DvcChannelCallback;

struct RdpShim {
    rdpContext context; /* FreeRDP allocates this extended context. */
    CRITICAL_SECTION mutex;
    HANDLE pump;
    HANDLE stop;
    BOOL connected;
    uint32_t disconnect_error_info;
    uint32_t disconnect_last_error;
    char disconnect_detail[256];
    const ConnectOptions *handshake;
    rdp_shim_token_cb token_cb;
    void *token_userdata;
    ConnectResult *result;
    size_t max_frame_bytes;
    BOOL avd;
    BOOL direct_broker_verified;
    BOOL direct_redirect;
    pEndPaint original_end_paint;
    DvcSlot dvc[DVC_CHANNEL_COUNT];
    DvcPlugin dvc_plugin;
    /* Text clipboard redirection; never held while taking `mutex`. */
    CRITICAL_SECTION clip_lock;
    CliprdrClientContext *cliprdr;
    BOOL clip_enabled;
    BOOL clip_ready;
    BOOL clip_remote_dirty;
    /* Bumped on every guest format list, local write commit, and channel
     * (re)connect; a data response only commits for the generation it was
     * requested in. */
    uint64_t clip_gen;
    BOOL clip_req_in_flight;
    uint64_t clip_req_gen;
    char *clip_cached_utf8;
    size_t clip_cached_len;
    char *clip_local_utf8; /* NUL-terminated text offered to the guest. */
    size_t clip_local_len;
    HANDLE clip_data_event;
    BOOL clip_data_ok;
};

static INIT_ONCE log_init = INIT_ONCE_STATIC_INIT;
static BOOL log_disabled;

static UINT VCAPITYPE rdpuse_dvc_plugin_entry(IDRDYNVC_ENTRY_POINTS *entry_points);

static PVIRTUALCHANNELENTRY shim_addin_provider(LPCSTR name, LPCSTR subsystem, LPCSTR type,
                                                DWORD flags)
{
    if (name && strcmp(name, "rdpuse_dvc") == 0 && (flags & FREERDP_ADDIN_CHANNEL_DYNAMIC))
        return (PVIRTUALCHANNELENTRY)(uintptr_t)rdpuse_dvc_plugin_entry;
    return freerdp_channels_load_static_addin_entry(name, subsystem, type, flags);
}

static BOOL CALLBACK disable_log(PINIT_ONCE once, PVOID param, PVOID *context)
{
    (void)once;
    (void)param;
    (void)context;
    /* WLog can print to worker stdout and trace headers containing credentials. */
    (void)SetEnvironmentVariableA("WLOG_FILTER", NULL);
    log_disabled = WLog_SetLogLevel(WLog_GetRoot(), WLOG_OFF);
    if (getenv("RDP_USE_DEBUG_FREERDP")) {
        /* Route non-credential channel logs (rdpdr / drive / drdynvc) to stderr only. */
        wLog *rdpdr_log = WLog_Get("com.freerdp.channels.rdpdr.client");
        wLog *drive_log = WLog_Get("com.freerdp.channels.drive.client");
        wLog *dvc_log = WLog_Get("com.freerdp.channels.drdynvc.client");
        wLog *addin_log = WLog_Get("com.freerdp.channels.addin");
        wLog *cmdline_log = WLog_Get("com.freerdp.client.common.cmdline");
        wLog *client_log = WLog_Get("com.freerdp.core.client");
        wLog *list[] = { rdpdr_log, drive_log, dvc_log, addin_log, cmdline_log, client_log };
        for (size_t i = 0; i < ARRAYSIZE(list); ++i) {
            if (list[i]) {
                (void)WLog_SetLogAppenderType(list[i], WLOG_APPENDER_CONSOLE);
                (void)WLog_ConfigureAppender(WLog_GetLogAppender(list[i]), "outputstream",
                                             (void *)"stderr");
                (void)WLog_SetLogLevel(list[i], WLOG_DEBUG);
            }
        }
    }
    (void)freerdp_register_addin_provider(shim_addin_provider, 0);
    return log_disabled;
}

static int dvc_slot_index(const char *channel_name)
{
    if (!channel_name)
        return -1;
    for (int i = 0; i < DVC_CHANNEL_COUNT; ++i) {
        if (strcmp(channel_name, DVC_CHANNEL_NAMES[i]) == 0)
            return i;
    }
    return -1;
}

static UINT dvc_on_data_received(IWTSVirtualChannelCallback *cb, wStream *data)
{
    DvcChannelCallback *self = (DvcChannelCallback *)cb;
    DvcSlot *slot = self->slot;
    const size_t avail = Stream_GetRemainingLength(data);
    if (avail == 0)
        return CHANNEL_RC_OK;

    EnterCriticalSection(&slot->lock);
    if (slot->rx_len + avail <= DVC_MAX_FRAME_BYTES + 4u) {
        if (slot->rx_len + avail > slot->rx_cap) {
            size_t new_cap = slot->rx_cap ? slot->rx_cap * 2u : 4096u;
            while (new_cap < slot->rx_len + avail)
                new_cap *= 2u;
            if (new_cap > DVC_MAX_FRAME_BYTES + 4u)
                new_cap = DVC_MAX_FRAME_BYTES + 4u;
            uint8_t *grown = realloc(slot->rx_buf, new_cap);
            if (grown) {
                slot->rx_buf = grown;
                slot->rx_cap = new_cap;
            }
        }
        if (slot->rx_buf && slot->rx_len + avail <= slot->rx_cap) {
            memcpy(slot->rx_buf + slot->rx_len, Stream_Pointer(data), avail);
            slot->rx_len += avail;
            if (slot->rx_len >= 4u) {
                const uint32_t frame_len = (uint32_t)slot->rx_buf[0] |
                                           ((uint32_t)slot->rx_buf[1] << 8) |
                                           ((uint32_t)slot->rx_buf[2] << 16) |
                                           ((uint32_t)slot->rx_buf[3] << 24);
                if (frame_len == 0 || frame_len > DVC_MAX_FRAME_BYTES) {
                    slot->rx_len = 0;
                } else if (slot->rx_len >= 4u + (size_t)frame_len) {
                    uint8_t *copy = malloc(frame_len);
                    if (copy) {
                        memcpy(copy, slot->rx_buf + 4u, frame_len);
                        free(slot->reply_buf);
                        slot->reply_buf = copy;
                        slot->reply_len = frame_len;
                        slot->reply_ready = TRUE;
                        SetEvent(slot->reply_event);
                    }
                    const size_t consumed = 4u + (size_t)frame_len;
                    const size_t rem = slot->rx_len - consumed;
                    if (rem > 0)
                        memmove(slot->rx_buf, slot->rx_buf + consumed, rem);
                    slot->rx_len = rem;
                }
            }
        }
    } else {
        slot->rx_len = 0;
    }
    LeaveCriticalSection(&slot->lock);
    return CHANNEL_RC_OK;
}

static UINT dvc_on_close(IWTSVirtualChannelCallback *cb)
{
    DvcChannelCallback *self = (DvcChannelCallback *)cb;
    DvcSlot *slot = self->slot;
    EnterCriticalSection(&slot->lock);
    if (slot->channel == self->channel) {
        slot->channel = NULL;
        slot->rx_len = 0;
        SetEvent(slot->reply_event);
    }
    LeaveCriticalSection(&slot->lock);
    free(self);
    return CHANNEL_RC_OK;
}

static UINT dvc_on_new_channel(IWTSListenerCallback *listener_cb, IWTSVirtualChannel *channel,
                               BYTE *data, BOOL *accept, IWTSVirtualChannelCallback **out_cb)
{
    (void)data;
    DvcListener *listener = (DvcListener *)listener_cb;
    DvcSlot *slot = &listener->shim->dvc[listener->slot_index];
    DvcChannelCallback *cb = calloc(1, sizeof(*cb));
    if (!cb) {
        *accept = FALSE;
        return CHANNEL_RC_NO_MEMORY;
    }
    cb->base.OnDataReceived = dvc_on_data_received;
    cb->base.OnClose = dvc_on_close;
    cb->slot = slot;
    cb->channel = channel;

    EnterCriticalSection(&slot->lock);
    slot->channel = channel;
    slot->epoch += 1;
    slot->rx_len = 0;
    LeaveCriticalSection(&slot->lock);

    *accept = TRUE;
    *out_cb = &cb->base;
    return CHANNEL_RC_OK;
}

static UINT dvc_plugin_initialize(IWTSPlugin *plugin, IWTSVirtualChannelManager *mgr)
{
    DvcPlugin *self = (DvcPlugin *)plugin;
    for (size_t i = 0; i < DVC_CHANNEL_COUNT; ++i) {
        self->listeners[i].base.OnNewChannelConnection = dvc_on_new_channel;
        self->listeners[i].shim = self->shim;
        self->listeners[i].slot_index = i;
        const UINT rc = mgr->CreateListener(mgr, DVC_CHANNEL_NAMES[i], 0,
                                            &self->listeners[i].base, NULL);
        if (rc != CHANNEL_RC_OK)
            return rc;
    }
    return CHANNEL_RC_OK;
}

static UINT dvc_plugin_terminated(IWTSPlugin *plugin)
{
    (void)plugin;
    return CHANNEL_RC_OK;
}

static UINT VCAPITYPE rdpuse_dvc_plugin_entry(IDRDYNVC_ENTRY_POINTS *entry_points)
{
    RdpShim *shim = (RdpShim *)entry_points->GetRdpContext(entry_points);
    if (!shim)
        return CHANNEL_RC_INITIALIZATION_ERROR;
    memset(&shim->dvc_plugin, 0, sizeof(shim->dvc_plugin));
    shim->dvc_plugin.shim = shim;
    shim->dvc_plugin.base.Initialize = dvc_plugin_initialize;
    shim->dvc_plugin.base.Terminated = dvc_plugin_terminated;
    return entry_points->RegisterPlugin(entry_points, "rdpuse_dvc", &shim->dvc_plugin.base);
}

static void clip_wipe(char **buf, size_t *len)
{
    if (*buf) {
        (void)SecureZeroMemory(*buf, *len);
        free(*buf);
    }
    *buf = NULL;
    *len = 0;
}

static char *clip_dup(const uint8_t *src, size_t len)
{
    char *copy = malloc(len + 1);
    if (copy) {
        if (len)
            memcpy(copy, src, len);
        copy[len] = '\0';
    }
    return copy;
}

static void clip_release(RdpShim *shim)
{
    clip_wipe(&shim->clip_cached_utf8, &shim->clip_cached_len);
    clip_wipe(&shim->clip_local_utf8, &shim->clip_local_len);
    if (shim->clip_data_event)
        CloseHandle(shim->clip_data_event);
    shim->clip_data_event = NULL;
    DeleteCriticalSection(&shim->clip_lock);
}

static BOOL clip_usable(const RdpShim *shim)
{
    return shim->clip_enabled && shim->cliprdr && shim->clip_ready;
}

static size_t put_utf16le(BYTE *dst, size_t units, uint32_t unit)
{
    dst[units * 2] = (BYTE)(unit & 0xffu);
    dst[units * 2 + 1] = (BYTE)(unit >> 8);
    return units + 1;
}

/* Encodes valid UTF-8 for the guest as NUL-terminated CRLF UTF-16LE text. */
static BYTE *clip_encode(const char *src, size_t len, UINT32 *out_bytes)
{
    /* Each input byte yields at most two output units (LF -> CR LF), plus NUL. */
    BYTE *dst = malloc((len * 2 + 1) * 2u);
    if (!dst)
        return NULL;
    size_t n = 0;
    for (size_t i = 0; i < len;) {
        const unsigned char lead = (unsigned char)src[i];
        size_t width = 1;
        uint32_t cp = lead;
        if (lead >= 0xf0) {
            width = 4;
            cp = lead & 0x07u;
        } else if (lead >= 0xe0) {
            width = 3;
            cp = lead & 0x0fu;
        } else if (lead >= 0xc0) {
            width = 2;
            cp = lead & 0x1fu;
        }
        if (i + width > len)
            break;
        for (size_t j = 1; j < width; ++j)
            cp = (cp << 6) | ((unsigned char)src[i + j] & 0x3fu);
        if (cp == '\n' && (i == 0 || src[i - 1] != '\r'))
            n = put_utf16le(dst, n, '\r');
        if (cp >= 0x10000) {
            cp -= 0x10000;
            n = put_utf16le(dst, n, 0xd800u | (cp >> 10));
            n = put_utf16le(dst, n, 0xdc00u | (cp & 0x3ffu));
        } else {
            n = put_utf16le(dst, n, cp);
        }
        i += width;
    }
    n = put_utf16le(dst, n, 0);
    *out_bytes = (UINT32)(n * 2);
    return dst;
}

/* Decodes CF_UNICODETEXT up to its first NUL into NUL-terminated UTF-8
 * (unpaired surrogates as U+FFFD). Returns NULL when the text exceeds
 * CLIP_MAX_TEXT_BYTES. */
static char *clip_decode(const BYTE *src, size_t bytes, size_t *out_len)
{
    const size_t units = bytes / 2;
    const size_t cap = units < CLIP_MAX_TEXT_BYTES / 3 ? units * 3 : CLIP_MAX_TEXT_BYTES;
    char *dst = malloc(cap + 1);
    if (!dst)
        return NULL;
    size_t n = 0;
    for (size_t i = 0; i < units;) {
        uint32_t cp = (uint32_t)src[i * 2] | ((uint32_t)src[i * 2 + 1] << 8);
        ++i;
        if (cp == 0)
            break;
        if (cp >= 0xd800 && cp <= 0xdbff && i < units) {
            const uint32_t low = (uint32_t)src[i * 2] | ((uint32_t)src[i * 2 + 1] << 8);
            if (low >= 0xdc00 && low <= 0xdfff) {
                cp = 0x10000 + ((cp - 0xd800) << 10) + (low - 0xdc00);
                ++i;
            }
        }
        if (cp >= 0xd800 && cp <= 0xdfff)
            cp = 0xfffd;
        const size_t width = cp < 0x80 ? 1 : cp < 0x800 ? 2 : cp < 0x10000 ? 3 : 4;
        if (n + width > cap) {
            (void)SecureZeroMemory(dst, n);
            free(dst);
            return NULL;
        }
        if (width == 1) {
            dst[n++] = (char)cp;
        } else {
            const BYTE leads[5] = { 0, 0, 0xc0, 0xe0, 0xf0 };
            for (size_t j = width; j-- > 1;) {
                dst[n + j] = (char)(0x80u | (cp & 0x3fu));
                cp >>= 6;
            }
            dst[n] = (char)(leads[width] | cp);
            n += width;
        }
    }
    dst[n] = '\0';
    *out_len = n;
    return dst;
}

static UINT clip_announce(CliprdrClientContext *clip, BOOL has_text)
{
    CLIPRDR_FORMAT format = { .formatId = CLIP_FORMAT_UNICODETEXT, .formatName = NULL };
    const CLIPRDR_FORMAT_LIST list = {
        .common = { .msgType = CB_FORMAT_LIST },
        .numFormats = has_text ? 1 : 0,
        .formats = has_text ? &format : NULL,
    };
    return clip->ClientFormatList(clip, &list);
}

static UINT clip_on_monitor_ready(CliprdrClientContext *clip, const CLIPRDR_MONITOR_READY *ready)
{
    (void)ready;
    RdpShim *shim = clip->custom;
    if (!shim)
        return CHANNEL_RC_OK;
    /* MS-RDPECLIP: the client answers Monitor Ready with its capabilities and format list. */
    CLIPRDR_GENERAL_CAPABILITY_SET general = {
        .capabilitySetType = CB_CAPSTYPE_GENERAL,
        .capabilitySetLength = CB_CAPSTYPE_GENERAL_LEN,
        .version = CB_CAPS_VERSION_2,
        .generalFlags = CB_USE_LONG_FORMAT_NAMES,
    };
    const CLIPRDR_CAPABILITIES caps = {
        .common = { .msgType = CB_CLIP_CAPS },
        .cCapabilitiesSets = 1,
        .capabilitySets = (CLIPRDR_CAPABILITY_SET *)&general,
    };
    EnterCriticalSection(&shim->clip_lock);
    UINT rc = clip->ClientCapabilities(clip, &caps);
    if (rc == CHANNEL_RC_OK)
        rc = clip_announce(clip, shim->clip_local_utf8 != NULL);
    shim->clip_ready = rc == CHANNEL_RC_OK;
    LeaveCriticalSection(&shim->clip_lock);
    return rc;
}

static UINT clip_on_server_format_list(CliprdrClientContext *clip, const CLIPRDR_FORMAT_LIST *list)
{
    RdpShim *shim = clip->custom;
    if (shim) {
        BOOL unicode = FALSE;
        for (UINT32 i = 0; i < list->numFormats; ++i)
            unicode = unicode || list->formats[i].formatId == CLIP_FORMAT_UNICODETEXT;
        EnterCriticalSection(&shim->clip_lock);
        ++shim->clip_gen;
        shim->clip_remote_dirty = unicode;
        /* The guest now owns its clipboard: stop offering our text, and a
         * clipboard without text holds no text. */
        clip_wipe(&shim->clip_local_utf8, &shim->clip_local_len);
        if (!unicode)
            clip_wipe(&shim->clip_cached_utf8, &shim->clip_cached_len);
        /* Wake a waiting read: its pending response is now superseded. The
         * request stays in flight until the guest answers it. */
        if (shim->clip_req_in_flight) {
            shim->clip_data_ok = FALSE;
            SetEvent(shim->clip_data_event);
        }
        LeaveCriticalSection(&shim->clip_lock);
    }
    const CLIPRDR_FORMAT_LIST_RESPONSE response = {
        .common = { .msgType = CB_FORMAT_LIST_RESPONSE, .msgFlags = CB_RESPONSE_OK },
    };
    return clip->ClientFormatListResponse(clip, &response);
}

static UINT clip_on_server_format_list_response(CliprdrClientContext *clip,
                                                const CLIPRDR_FORMAT_LIST_RESPONSE *response)
{
    (void)clip;
    (void)response;
    return CHANNEL_RC_OK;
}

static UINT clip_on_server_data_request(CliprdrClientContext *clip,
                                        const CLIPRDR_FORMAT_DATA_REQUEST *request)
{
    RdpShim *shim = clip->custom;
    CLIPRDR_FORMAT_DATA_RESPONSE response = {
        .common = { .msgType = CB_FORMAT_DATA_RESPONSE, .msgFlags = CB_RESPONSE_FAIL },
    };
    const UINT32 format = request->requestedFormatId;
    BYTE *data = NULL;
    if (shim && format == CLIP_FORMAT_UNICODETEXT) {
        EnterCriticalSection(&shim->clip_lock);
        if (shim->clip_local_utf8)
            data = clip_encode(shim->clip_local_utf8, shim->clip_local_len,
                               &response.common.dataLen);
        LeaveCriticalSection(&shim->clip_lock);
    }
    if (data) {
        response.common.msgFlags = CB_RESPONSE_OK;
        response.requestedFormatData = data;
    }
    const UINT rc = clip->ClientFormatDataResponse(clip, &response);
    if (data) {
        (void)SecureZeroMemory(data, response.common.dataLen);
        free(data);
    }
    return rc;
}

static UINT clip_on_server_data_response(CliprdrClientContext *clip,
                                         const CLIPRDR_FORMAT_DATA_RESPONSE *response)
{
    RdpShim *shim = clip->custom;
    if (!shim)
        return CHANNEL_RC_OK;
    EnterCriticalSection(&shim->clip_lock);
    if (shim->clip_req_in_flight) {
        char *text = NULL;
        size_t len = 0;
        const size_t bytes = response->common.dataLen;
        /* A response requested before a newer format list or write is stale. */
        if (shim->clip_req_gen == shim->clip_gen &&
            (response->common.msgFlags & CB_RESPONSE_OK) &&
            (bytes == 0 || response->requestedFormatData))
            text = clip_decode(response->requestedFormatData, bytes, &len);
        if (text) {
            clip_wipe(&shim->clip_cached_utf8, &shim->clip_cached_len);
            shim->clip_cached_utf8 = text;
            shim->clip_cached_len = len;
            shim->clip_remote_dirty = FALSE;
        }
        shim->clip_data_ok = text != NULL;
        shim->clip_req_in_flight = FALSE;
        SetEvent(shim->clip_data_event);
    }
    LeaveCriticalSection(&shim->clip_lock);
    return CHANNEL_RC_OK;
}

/* Channels whose FreeRDP handlers draw into the GDI framebuffer. For some of the others, such as
 * `ainput`, that handler aborts the process unless the context is an rdpClientContext, and ours
 * is not. */
static BOOL is_gdi_channel(const char *name)
{
    return strcmp(name, RDPGFX_DVC_CHANNEL_NAME) == 0 ||
           strcmp(name, GEOMETRY_DVC_CHANNEL_NAME) == 0 ||
           strcmp(name, VIDEO_CONTROL_DVC_CHANNEL_NAME) == 0 ||
           strcmp(name, VIDEO_DATA_DVC_CHANNEL_NAME) == 0;
}

static void on_channel_connected(void *context, const ChannelConnectedEventArgs *e)
{
    RdpShim *shim = (RdpShim *)context;
    if (shim && shim->clip_enabled && e->pInterface &&
        strcmp(e->name, CLIPRDR_SVC_CHANNEL_NAME) == 0) {
        CliprdrClientContext *clip = (CliprdrClientContext *)e->pInterface;
        clip->custom = shim;
        clip->MonitorReady = clip_on_monitor_ready;
        clip->ServerFormatList = clip_on_server_format_list;
        clip->ServerFormatListResponse = clip_on_server_format_list_response;
        clip->ServerFormatDataRequest = clip_on_server_data_request;
        clip->ServerFormatDataResponse = clip_on_server_data_response;
        EnterCriticalSection(&shim->clip_lock);
        shim->cliprdr = clip;
        shim->clip_ready = FALSE;
        ++shim->clip_gen;
        shim->clip_req_in_flight = FALSE;
        LeaveCriticalSection(&shim->clip_lock);
    }
    if (is_gdi_channel(e->name))
        freerdp_client_OnChannelConnectedEventHandler(context, e);
}

static void on_channel_disconnected(void *context, const ChannelDisconnectedEventArgs *e)
{
    RdpShim *shim = (RdpShim *)context;
    if (shim && e->pInterface && strcmp(e->name, CLIPRDR_SVC_CHANNEL_NAME) == 0) {
        CliprdrClientContext *clip = (CliprdrClientContext *)e->pInterface;
        EnterCriticalSection(&shim->clip_lock);
        if (shim->cliprdr == clip) {
            shim->cliprdr = NULL;
            shim->clip_ready = FALSE;
            ++shim->clip_gen;
            shim->clip_req_in_flight = FALSE;
            shim->clip_data_ok = FALSE;
            SetEvent(shim->clip_data_event);
        }
        clip->custom = NULL;
        LeaveCriticalSection(&shim->clip_lock);
    }
    if (is_gdi_channel(e->name))
        freerdp_client_OnChannelDisconnectedEventHandler(context, e);
}

static BOOL fingerprint_matches(const char *pin, const char *observed)
{
    if (!pin || !observed)
        return FALSE;
    for (;;) {
        while (*pin == ':')
            ++pin;
        while (*observed == ':')
            ++observed;
        if (tolower((unsigned char)*pin) != tolower((unsigned char)*observed))
            return FALSE;
        if (*pin == '\0')
            return TRUE;
        ++pin;
        ++observed;
    }
}

/* System CA chain and hostname only: never fall back to FreeRDP's TOFU store. */
static BOOL system_trusts(const rdpCertificate *cert, const char *host)
{
    return freerdp_certificate_verify(cert, NULL) &&
           freerdp_certificate_matches_hostname(cert, host, strlen(host));
}

static DWORD verify_certificate_ex(freerdp *instance, const char *host, UINT16 port,
                                   const char *name, const char *subject, const char *issuer,
                                   const char *pem, DWORD flags)
{
    (void)port;
    (void)name;
    (void)subject;
    (void)issuer;
    RdpShim *shim = (RdpShim *)instance->context;
    const UINT32 protocol = freerdp_settings_get_uint32(shim->context.settings,
                                                       FreeRDP_SelectedProtocol);
    const BOOL outer = (flags & (VERIFY_CERT_FLAG_GATEWAY | VERIFY_CERT_FLAG_HTTP)) != 0;
    /* RDS AAD authenticates the inner session host through the CA-verified gateway. */
    if (shim->avd && !outer &&
        freerdp_settings_get_bool(shim->context.settings, FreeRDP_AadSecurity) &&
        freerdp_settings_get_bool(shim->context.settings, FreeRDP_GatewayArmTransport))
        return 2;
    if ((!shim->handshake && !shim->direct_redirect) || !pem || !(flags & VERIFY_CERT_FLAG_FP_IS_PEM))
        return 0;

    rdpCertificate *cert = freerdp_certificate_new_from_pem(pem);
    DWORD accepted = 0;
    if (shim->avd) {
        accepted = outer && cert && system_trusts(cert, host);
    } else if (cert && !outer && shim->direct_redirect &&
               (flags & VERIFY_CERT_FLAG_REDIRECT) && protocol == RDP_NEG_RDSTLS) {
        const rdpCertificate *target = freerdp_settings_get_pointer(
            shim->context.settings, FreeRDP_RedirectionTargetCertificate);
        char *expected = target ? freerdp_certificate_get_fingerprint_by_hash(target, "sha256") : NULL;
        char *observed = freerdp_certificate_get_fingerprint_by_hash(cert, "sha256");
        accepted = fingerprint_matches(expected, observed);
        free(expected);
        free(observed);
    } else if (cert && !outer && !shim->direct_redirect && !(flags & VERIFY_CERT_FLAG_REDIRECT) &&
               (protocol == RDP_NEG_HYBRID || protocol == RDP_NEG_HYBRID_EX)) {
        /* A fingerprint that only an agent named does not replace the host's own trust.
         * @compass person-confirms-server-certificate */
        const char *pin = shim->handshake->pin;
        char *observed = freerdp_certificate_get_fingerprint_by_hash(cert, "sha256");
        accepted = (!pin || fingerprint_matches(pin, observed)) &&
                   ((pin && shim->handshake->pin_vouched) || system_trusts(cert, host));
        shim->direct_broker_verified = accepted != 0;
        if (!accepted && observed) {
            snprintf(shim->result->observed_sha256, sizeof(shim->result->observed_sha256), "%s", observed);
            shim->result->status = SHIM_CERTIFICATE_UNTRUSTED;
        }
        free(observed);
    }
    freerdp_certificate_free(cert);
    return accepted;
}

static BOOL redirect(freerdp *instance)
{
    RdpShim *shim = (RdpShim *)instance->context;
    if (shim->avd)
        return TRUE;
    rdpSettings *s = shim->context.settings;
    const UINT32 flags = freerdp_settings_get_uint32(s, FreeRDP_RedirectionFlags);
    const UINT32 required = LB_LOAD_BALANCE_INFO | LB_USERNAME | LB_PASSWORD |
                            LB_PASSWORD_IS_PK_ENCRYPTED | LB_REDIRECTION_GUID | LB_TARGET_CERTIFICATE;
    const UINT32 alternate_host = LB_TARGET_NET_ADDRESS | LB_TARGET_FQDN |
                                  LB_TARGET_NETBIOS_NAME | LB_TARGET_NET_ADDRESSES;
    /* With a routing token, FreeRDP reconnects to the same host and port.
     * @compass session-discovery-and-auth */
    if (!shim->direct_broker_verified || (flags & alternate_host) || (flags & required) != required ||
        !freerdp_settings_get_pointer(s, FreeRDP_RedirectionTargetCertificate))
        return FALSE;
    shim->direct_redirect = TRUE;
    return freerdp_settings_set_string(s, FreeRDP_Password, NULL) &&
           freerdp_settings_set_bool(s, FreeRDP_NlaSecurity, FALSE) &&
           freerdp_settings_set_bool(s, FreeRDP_ExtSecurity, FALSE);
}

static DWORD verify_changed_certificate_ex(freerdp *instance, const char *host, UINT16 port,
                                           const char *name, const char *subject, const char *issuer,
                                           const char *new_pem, const char *old_subject,
                                           const char *old_issuer, const char *old_fp, DWORD flags)
{
    (void)old_subject;
    (void)old_issuer;
    (void)old_fp;
    return verify_certificate_ex(instance, host, port, name, subject, issuer, new_pem, flags);
}

static int verify_x509(freerdp *instance, const BYTE *pem, size_t length,
                       const char *host, UINT16 port, DWORD flags)
{
    (void)length; /* FreeRDP passes its NUL-terminated PEM chain. */
    const DWORD accepted = verify_certificate_ex(
        instance, host, port, NULL, NULL, NULL, (const char *)pem,
        flags | VERIFY_CERT_FLAG_FP_IS_PEM);
    return accepted ? 1 : 0;
}

static BOOL shim_get_common_access_token(rdpContext *context, AccessTokenType type, char **token,
                                         size_t count, ...)
{
    RdpShim *shim = (RdpShim *)context;
    *token = NULL;
    const ConnectOptions *auth = shim->handshake;
    if (!auth)
        return FALSE;
    if (type == ACCESS_TOKEN_TYPE_AVD) {
        if (!auth->gateway_bearer)
            return FALSE;
        *token = _strdup(auth->gateway_bearer);
    } else if (type == ACCESS_TOKEN_TYPE_AAD) {
        if (shim->token_cb && count >= 1) {
            va_list ap;
            va_start(ap, count);
            const char *scope = va_arg(ap, char *);
            const char *req_cnf = count >= 2 ? va_arg(ap, char *) : NULL;
            va_end(ap);

            char buf[16384];
            if (scope && shim->token_cb(shim->token_userdata, scope, req_cnf ? req_cnf : "",
                                        buf, sizeof(buf)) == 0) {
                *token = _strdup(buf);
                (void)SecureZeroMemory(buf, sizeof(buf));
                return *token != NULL;
            }
        }
        if (auth->aad_target_token)
            *token = _strdup(auth->aad_target_token);
    }
    return *token != NULL;
}

/*
 * Invariants shared by BOTH Direct RDP and AVD sessions.
 * Applied after any .rdpw file parsing so worker-required guarantees
 * (GDI framebuffer rendering, external certificate callbacks, dynamic channel,
 * optional bootstrap drive, no silent auto-reconnect) can never drift apart.
 */
static BOOL configure_common(rdpSettings *s, const ConnectOptions *options)
{
    if (!freerdp_settings_set_uint32(s, FreeRDP_DesktopWidth, options->width) ||
        !freerdp_settings_set_uint32(s, FreeRDP_DesktopHeight, options->height) ||
        !freerdp_settings_set_uint32(s, FreeRDP_ColorDepth, 32) ||
        !freerdp_settings_set_bool(s, FreeRDP_ExternalCertificateManagement, TRUE) ||
        !freerdp_settings_set_string(s, FreeRDP_CertificateAcceptedFingerprints, NULL) ||
        !freerdp_settings_set_bool(s, FreeRDP_IgnoreCertificate, FALSE) ||
        !freerdp_settings_set_bool(s, FreeRDP_AutoReconnectionEnabled, FALSE) ||
        !freerdp_settings_set_bool(s, FreeRDP_AsyncUpdate, FALSE) ||
        !freerdp_settings_set_bool(s, FreeRDP_SupportMultitransport, FALSE) ||
        !freerdp_settings_set_bool(s, FreeRDP_SupportGraphicsPipeline, !options->gateway) ||
        !freerdp_settings_set_bool(s, FreeRDP_SupportDynamicChannels, TRUE) ||
        /* Otherwise FreeRDP handles these channels in a thread of its own, which draws into the
         * framebuffer, and frees it, while a screenshot is copied. */
        !freerdp_settings_set_bool(s, FreeRDP_SynchronousDynamicChannels, !options->gateway) ||
        !freerdp_settings_set_bool(s, FreeRDP_RedirectClipboard, options->clipboard ? TRUE : FALSE) ||
        !freerdp_settings_set_bool(s, FreeRDP_UseRdpSecurityLayer, FALSE) ||
        !freerdp_settings_set_bool(s, FreeRDP_RdpSecurity, FALSE))
        return FALSE;

    const char *const dvc_args[] = { "rdpuse_dvc" };
    if (!freerdp_client_add_dynamic_channel(s, 1, dvc_args))
        return FALSE;

    /* Clear any DrivesToRedirect imported from an AVD .rdpw so only our bundled
     * read-only RdpUseRelease drive can ever be redirected (never arbitrary host drives). */
    if (!freerdp_settings_set_string(s, FreeRDP_DrivesToRedirect, NULL) ||
        !freerdp_settings_set_bool(s, FreeRDP_RedirectDrives, FALSE) ||
        !freerdp_settings_set_bool(s, FreeRDP_RedirectHomeDrive, FALSE))
        return FALSE;

    if (options->bootstrap_drive_dir && options->bootstrap_drive_dir[0] != '\0') {
        const char *const drive_args[] = { "drive", "RdpUseRelease", options->bootstrap_drive_dir };
        if (!freerdp_settings_set_bool(s, FreeRDP_DeviceRedirection, TRUE) ||
            !freerdp_client_add_device_channel(s, 3, drive_args))
            return FALSE;
    } else if (!freerdp_settings_set_bool(s, FreeRDP_DeviceRedirection, FALSE)) {
        return FALSE;
    }
    if (getenv("RDP_USE_DEBUG_FREERDP")) {
        fprintf(stderr,
                "rdp-worker: configure_common drive_dir=%s device_redirection=%d device_count=%u\n",
                options->bootstrap_drive_dir ? options->bootstrap_drive_dir : "(null)",
                freerdp_settings_get_bool(s, FreeRDP_DeviceRedirection),
                freerdp_settings_get_uint32(s, FreeRDP_DeviceCount));
        fflush(stderr);
    }

    /* No wallpaper, no window contents while dragging, no menu animations, themes or cursor
     * shadow. That changes what the desktop looks like, so it is off by default. */
    if (options->reduced_effects) {
        if (!freerdp_settings_set_uint32(s, FreeRDP_PerformanceFlags, 0x2f))
            return FALSE;
        freerdp_performance_flags_split(s);
    }

    return !options->username ||
           freerdp_settings_set_string(s, FreeRDP_Username, options->username);
}

static BOOL configure(RdpShim *shim, const ConnectOptions *options)
{
    rdpSettings *s = shim->context.settings;
    if (!shim->avd) {
        if (!configure_common(s, options))
            return FALSE;
        return freerdp_settings_set_string(s, FreeRDP_ServerHostname, options->host) &&
               freerdp_settings_set_uint32(s, FreeRDP_ServerPort, options->port) &&
               freerdp_settings_set_bool(s, FreeRDP_NegotiateSecurityLayer, TRUE) &&
               freerdp_settings_set_bool(s, FreeRDP_RdstlsSecurity, FALSE) &&
               freerdp_settings_set_bool(s, FreeRDP_NlaSecurity, TRUE) &&
               freerdp_settings_set_bool(s, FreeRDP_TlsSecurity, TRUE) &&
               freerdp_settings_set_bool(s, FreeRDP_ExtSecurity, TRUE) &&
               freerdp_settings_set_bool(s, FreeRDP_AadSecurity, FALSE) &&
               freerdp_set_gateway_usage_method(s, TSC_PROXY_MODE_NONE_DIRECT) &&
               freerdp_settings_set_string(s, FreeRDP_Password, options->password) &&
               freerdp_settings_set_string(s, FreeRDP_Domain, options->domain);
    }

    if (options->rdpw_content) {
        rdpFile *file = freerdp_client_rdp_file_new();
        if (!file)
            return FALSE;
        const BOOL parsed = freerdp_client_parse_rdp_file_buffer(
                                file, (const BYTE *)options->rdpw_content,
                                strlen(options->rdpw_content)) &&
                            freerdp_client_populate_settings_from_rdp_file(file, s);
        freerdp_client_rdp_file_free(file);
        if (!parsed)
            return FALSE;
    }
    if (!configure_common(s, options))
        return FALSE;
    return freerdp_settings_set_bool(s, FreeRDP_AudioPlayback, FALSE) &&
           freerdp_settings_set_bool(s, FreeRDP_AudioCapture, FALSE) &&
           freerdp_settings_set_bool(s, FreeRDP_RedirectWebAuthN, TRUE) &&
           freerdp_settings_set_uint32(s, FreeRDP_AuthenticationLevel, 2) &&
           freerdp_settings_set_bool(s, FreeRDP_NlaSecurity, FALSE) &&
           freerdp_settings_set_bool(s, FreeRDP_ExtSecurity, FALSE) &&
           freerdp_settings_set_bool(s, FreeRDP_TlsSecurity, FALSE) &&
           freerdp_settings_set_bool(s, FreeRDP_AadSecurity, TRUE) &&
           freerdp_set_gateway_usage_method(s, TSC_PROXY_MODE_DIRECT) &&
           freerdp_settings_set_bool(s, FreeRDP_GatewayEnabled, TRUE) &&
           freerdp_settings_set_bool(s, FreeRDP_GatewayAvdUseTenantid, TRUE) &&
           freerdp_settings_set_bool(s, FreeRDP_GatewayArmTransport, TRUE) &&
           freerdp_settings_set_bool(s, FreeRDP_GatewayHttpTransport, TRUE) &&
           freerdp_settings_set_bool(s, FreeRDP_GatewayHttpUseWebsockets, TRUE) &&
           freerdp_settings_set_bool(s, FreeRDP_GatewayRpcTransport, FALSE) &&
           freerdp_settings_set_string(s, FreeRDP_GatewayHttpExtAuthBearer, NULL) &&
           freerdp_set_common_access_token(&shim->context, shim_get_common_access_token);
}

static BOOL valid_geometry(const RdpShim *shim, UINT32 width, UINT32 height)
{
    return width && width <= UINT16_MAX && height && height <= UINT16_MAX &&
           width <= shim->max_frame_bytes / 4 / height;
}

static BOOL end_paint(rdpContext *context)
{
    const RdpShim *shim = (const RdpShim *)context;
    return valid_geometry(shim, context->gdi->width, context->gdi->height) &&
           (!shim->original_end_paint || shim->original_end_paint(context));
}

static BOOL resize_desktop(rdpContext *context)
{
    const UINT32 width = freerdp_settings_get_uint32(context->settings, FreeRDP_DesktopWidth);
    const UINT32 height = freerdp_settings_get_uint32(context->settings, FreeRDP_DesktopHeight);
    return valid_geometry((RdpShim *)context, width, height) && gdi_resize(context->gdi, width, height);
}

static BOOL pre_connect(freerdp *instance)
{
    rdpContext *context = instance->context;
    if (!context || !context->channels || !context->settings)
        return FALSE;
    PubSub_SubscribeChannelConnected(context->pubSub, on_channel_connected);
    PubSub_SubscribeChannelDisconnected(context->pubSub, on_channel_disconnected);
    if (getenv("RDP_USE_DEBUG_FREERDP")) {
        fprintf(stderr,
                "rdp-worker: pre_connect device_redirection=%d device_count=%u static_channels=%u dynamic_channels=%u\n",
                freerdp_settings_get_bool(context->settings, FreeRDP_DeviceRedirection),
                freerdp_settings_get_uint32(context->settings, FreeRDP_DeviceCount),
                freerdp_settings_get_uint32(context->settings, FreeRDP_StaticChannelCount),
                freerdp_settings_get_uint32(context->settings, FreeRDP_DynamicChannelCount));
        fflush(stderr);
    }
    return TRUE;
}

static void post_disconnect(freerdp *instance)
{
    if (instance && instance->context && instance->context->pubSub) {
        PubSub_UnsubscribeChannelConnected(instance->context->pubSub, on_channel_connected);
        PubSub_UnsubscribeChannelDisconnected(instance->context->pubSub, on_channel_disconnected);
    }
    gdi_free(instance);
}

static BOOL post_connect(freerdp *instance)
{
    rdpContext *context = instance->context;
    RdpShim *shim = (RdpShim *)context;
    const UINT32 width = freerdp_settings_get_uint32(context->settings, FreeRDP_DesktopWidth);
    const UINT32 height = freerdp_settings_get_uint32(context->settings, FreeRDP_DesktopHeight);
    if (!valid_geometry(shim, width, height)) {
        if (shim->result)
            shim->result->status = SHIM_INVALID_FRAME;
        return FALSE;
    }
    if (!gdi_init(instance, PIXEL_FORMAT_RGBA32))
        return FALSE;
    shim->original_end_paint = context->update->EndPaint;
    context->update->EndPaint = end_paint;
    context->update->DesktopResize = resize_desktop;
    return TRUE;
}

static DWORD WINAPI pump_events(LPVOID arg)
{
    RdpShim *shim = arg;
    rdpContext *context = &shim->context;
    HANDLE events[MAXIMUM_WAIT_OBJECTS] = { shim->stop };
    for (;;) {
        EnterCriticalSection(&shim->mutex);
        const DWORD count = freerdp_get_event_handles(context, events + 1, ARRAYSIZE(events) - 1);
        LeaveCriticalSection(&shim->mutex);
        if (!count)
            break;
        const DWORD ready = WaitForMultipleObjects(count + 1, events, FALSE, INFINITE);
        if (ready == WAIT_OBJECT_0 || ready - WAIT_OBJECT_0 > count)
            break;
        /* Serialize every update through EndPaint (and resize) with capture and input. */
        EnterCriticalSection(&shim->mutex);
        const BOOL checked = freerdp_check_event_handles(context);
        const BOOL shall_disc = freerdp_shall_disconnect_context(context);
        const BOOL live = checked && !shall_disc;
        shim->connected = live;
        if (!live) {
            const UINT32 last_err = freerdp_get_last_error(context);
            const UINT32 disc_reason = freerdp_error_info(context->instance);
            shim->disconnect_last_error = last_err;
            shim->disconnect_error_info = disc_reason;
            const char *info_name = disc_reason ? freerdp_get_error_info_name(disc_reason) : NULL;
            const char *info_str = disc_reason ? freerdp_get_error_info_string(disc_reason) : NULL;
            const char *err_str = last_err ? freerdp_get_last_error_string(last_err) : NULL;
            if (disc_reason && info_name && info_str && info_str[0]) {
                snprintf(shim->disconnect_detail, sizeof(shim->disconnect_detail),
                         "%s (0x%08x): %s", info_name, disc_reason, info_str);
            } else if (disc_reason && info_name) {
                snprintf(shim->disconnect_detail, sizeof(shim->disconnect_detail),
                         "%s (0x%08x)", info_name, disc_reason);
            } else if (last_err && err_str && err_str[0]) {
                snprintf(shim->disconnect_detail, sizeof(shim->disconnect_detail),
                         "%s (0x%08x)", err_str, last_err);
            } else if (last_err) {
                snprintf(shim->disconnect_detail, sizeof(shim->disconnect_detail),
                         "FreeRDP disconnect (0x%08x)", last_err);
            } else {
                snprintf(shim->disconnect_detail, sizeof(shim->disconnect_detail),
                         "remote RDP connection closed");
            }
            if (getenv("RDP_USE_DEBUG_FREERDP")) {
                fprintf(stderr,
                        "rdp-worker: pump_events exit checked=%d shall_disc=%d last_error=0x%08x (%s) error_info=0x%08x (%s)\n",
                        checked, shall_disc, last_err,
                        err_str ? err_str : "", disc_reason,
                        info_name ? info_name : "");
                fflush(stderr);
            }
        }
        LeaveCriticalSection(&shim->mutex);
        if (!live)
            break;
    }
    EnterCriticalSection(&shim->mutex);
    shim->connected = FALSE;
    LeaveCriticalSection(&shim->mutex);
    return 0;
}

RdpShim *rdp_shim_connect(const ConnectOptions *options, ConnectResult *result,
                          rdp_shim_token_cb token_cb, void *token_userdata)
{
    result->status = SHIM_CONNECTION_FAILED;
    if (!InitOnceExecuteOnce(&log_init, disable_log, NULL, NULL) || !log_disabled)
        return NULL;
    freerdp *instance = freerdp_new();
    if (!instance)
        return NULL;
    instance->ContextSize = sizeof(RdpShim);
    instance->PreConnect = pre_connect;
    /* Without this FreeRDP never loads `rdpdr`, and the guest does not see the release drive. */
    instance->LoadChannels = freerdp_client_load_channels;
    instance->PostConnect = post_connect;
    instance->PostDisconnect = post_disconnect;
    instance->Redirect = redirect;
    instance->VerifyCertificateEx = verify_certificate_ex;
    instance->VerifyChangedCertificateEx = verify_changed_certificate_ex;
    instance->VerifyX509Certificate = verify_x509;
    if (!freerdp_context_new(instance))
        goto free_instance;

    RdpShim *shim = (RdpShim *)instance->context;
    shim->handshake = options;
    shim->token_cb = token_cb;
    shim->token_userdata = token_userdata;
    shim->result = result;
    shim->avd = options->gateway != NULL;
    shim->max_frame_bytes = options->max_frame_bytes;
    InitializeCriticalSection(&shim->mutex);
    for (size_t i = 0; i < DVC_CHANNEL_COUNT; ++i) {
        InitializeCriticalSection(&shim->dvc[i].lock);
        InitializeCriticalSection(&shim->dvc[i].call_lock);
        shim->dvc[i].reply_event = CreateEvent(NULL, TRUE, FALSE, NULL);
    }
    InitializeCriticalSection(&shim->clip_lock);
    shim->clip_enabled = options->clipboard != 0;
    shim->clip_data_event = CreateEvent(NULL, TRUE, FALSE, NULL);
    shim->stop = CreateEvent(NULL, TRUE, FALSE, NULL);
    if (!shim->stop || !shim->clip_data_event)
        goto close_stop;
    const BOOL configured = configure(shim, options);
    const BOOL connected = configured && freerdp_connect(instance);
    if (!connected) {
        result->native_error = freerdp_get_last_error(&shim->context);
        rdpSettings *s = shim->context.settings;
        (void)freerdp_settings_set_string(s, FreeRDP_Password, NULL);
        (void)freerdp_settings_set_string(s, FreeRDP_GatewayAccessToken, NULL);
        (void)freerdp_settings_set_string(s, FreeRDP_GatewayHttpExtAuthBearer, NULL);
        if (shim->avd && configured) {
            /* FreeRDP 3.34 can leave a dangling RdpServerCertificate after a failed
             * RDS AAD retry, causing freerdp_context_free() to abort before the
             * one-shot worker can return its structured IPC error. */
            CloseHandle(shim->stop);
            clip_release(shim);
            DeleteCriticalSection(&shim->mutex);
            return NULL;
        }
        goto close_stop;
    }

    shim->handshake = NULL;
    shim->token_cb = NULL;
    shim->token_userdata = NULL;
    shim->result = NULL;
    rdpSettings *s = shim->context.settings;
    (void)freerdp_settings_set_string(s, FreeRDP_Password, NULL);
    (void)freerdp_settings_set_string(s, FreeRDP_GatewayAccessToken, NULL);
    (void)freerdp_settings_set_string(s, FreeRDP_GatewayHttpExtAuthBearer, NULL);
    result->width = shim->context.gdi->width;
    result->height = shim->context.gdi->height;
    shim->connected = TRUE;
    shim->pump = CreateThread(NULL, 0, pump_events, shim, 0, NULL);
    if (!shim->pump)
        goto disconnect;
    result->status = SHIM_OK;
    return shim;

disconnect:
    (void)freerdp_disconnect(instance);
close_stop:
    if (shim->stop)
        CloseHandle(shim->stop);
    clip_release(shim);
    for (size_t i = 0; i < DVC_CHANNEL_COUNT; ++i) {
        if (shim->dvc[i].reply_event)
            CloseHandle(shim->dvc[i].reply_event);
        free(shim->dvc[i].rx_buf);
        free(shim->dvc[i].reply_buf);
        DeleteCriticalSection(&shim->dvc[i].call_lock);
        DeleteCriticalSection(&shim->dvc[i].lock);
    }
    DeleteCriticalSection(&shim->mutex);
    freerdp_context_free(instance);
free_instance:
    freerdp_free(instance);
    return NULL;
}

typedef uint8_t *(*FrameBuffer)(void *, uint32_t, uint32_t);

int rdp_shim_capture_rgba(RdpShim *shim, FrameBuffer buffer, void *output)
{
    EnterCriticalSection(&shim->mutex);
    int status = SHIM_DISCONNECTED;
    if (shim->connected) {
        const rdpGdi *gdi = shim->context.gdi;
        uint8_t *dst = buffer(output, gdi->width, gdi->height);
        status = SHIM_INVALID_FRAME;
        if (dst) {
            const size_t row_bytes = (size_t)gdi->width * 4;
            for (INT32 y = 0; y < gdi->height; ++y) {
                const uint8_t *restrict src = gdi->primary_buffer + (size_t)y * gdi->stride;
                uint8_t *restrict row = dst + (size_t)y * row_bytes;
                /* GDI alpha is not meaningful for an opaque desktop. */
                for (size_t x = 0; x < row_bytes; x += 4) {
                    row[x] = src[x];
                    row[x + 1] = src[x + 1];
                    row[x + 2] = src[x + 2];
                    row[x + 3] = 255;
                }
            }
            status = SHIM_OK;
        }
    }
    LeaveCriticalSection(&shim->mutex);
    return status;
}

int rdp_shim_send_mouse(RdpShim *shim, uint16_t flags, uint16_t x, uint16_t y)
{
    EnterCriticalSection(&shim->mutex);
    const rdpGdi *gdi = shim->context.gdi;
    const BOOL ok = shim->connected && x < gdi->width && y < gdi->height &&
                    freerdp_input_send_mouse_event(shim->context.input, flags, x, y);
    LeaveCriticalSection(&shim->mutex);
    return ok;
}

int rdp_shim_send_key(RdpShim *shim, uint32_t scan, int down)
{
    EnterCriticalSection(&shim->mutex);
    const BOOL ok = shim->connected &&
                    freerdp_input_send_keyboard_event_ex(shim->context.input, down, FALSE, scan);
    LeaveCriticalSection(&shim->mutex);
    return ok;
}

int rdp_shim_send_unicode(RdpShim *shim, uint16_t unit)
{
    EnterCriticalSection(&shim->mutex);
    rdpInput *input = shim->context.input;
    const BOOL ok = shim->connected && freerdp_input_send_unicode_keyboard_event(input, 0, unit) &&
                    freerdp_input_send_unicode_keyboard_event(input, KBD_FLAGS_RELEASE, unit);
    LeaveCriticalSection(&shim->mutex);
    return ok;
}

int rdp_shim_is_connected(RdpShim *shim)
{
    EnterCriticalSection(&shim->mutex);
    const BOOL connected = shim->connected;
    LeaveCriticalSection(&shim->mutex);
    return connected;
}

/* Returns the guest clipboard text, fetching it when the guest announced newer
 * text. A failed or timed-out fetch returns the previous text with *out_cached
 * set so callers can tell it may be stale. */
int rdp_shim_clipboard_read(RdpShim *shim, uint8_t *out_buf, size_t out_cap, size_t *out_len,
                            int *out_cached, uint32_t timeout_ms)
{
    if (!rdp_shim_is_connected(shim))
        return SHIM_DISCONNECTED;
    EnterCriticalSection(&shim->clip_lock);
    if (!clip_usable(shim)) {
        LeaveCriticalSection(&shim->clip_lock);
        return SHIM_CLIPBOARD_DISABLED;
    }
    int cached = 1;
    /* While an earlier request is unanswered, a second one would make the
     * guest's responses ambiguous: serve the cache until it lands. */
    if (shim->clip_remote_dirty && !shim->clip_req_in_flight) {
        const CLIPRDR_FORMAT_DATA_REQUEST request = {
            .common = { .msgType = CB_FORMAT_DATA_REQUEST, .dataLen = 4 },
            .requestedFormatId = CLIP_FORMAT_UNICODETEXT,
        };
        ResetEvent(shim->clip_data_event);
        shim->clip_data_ok = FALSE;
        shim->clip_req_in_flight = TRUE;
        shim->clip_req_gen = shim->clip_gen;
        if (shim->cliprdr->ClientFormatDataRequest(shim->cliprdr, &request) == CHANNEL_RC_OK) {
            LeaveCriticalSection(&shim->clip_lock);
            HANDLE waits[2] = { shim->clip_data_event, shim->stop };
            const DWORD wait_rc =
                WaitForMultipleObjects(2, waits, FALSE, timeout_ms ? timeout_ms : 5000u);
            /* `mutex` is never taken while holding `clip_lock`. */
            const BOOL connected = wait_rc != WAIT_OBJECT_0 + 1 && rdp_shim_is_connected(shim);
            EnterCriticalSection(&shim->clip_lock);
            if (!connected) {
                LeaveCriticalSection(&shim->clip_lock);
                return SHIM_DISCONNECTED;
            }
            if (!clip_usable(shim)) {
                LeaveCriticalSection(&shim->clip_lock);
                return SHIM_CLIPBOARD_DISABLED;
            }
            cached = wait_rc == WAIT_OBJECT_0 && shim->clip_data_ok ? 0 : 1;
        } else {
            shim->clip_req_in_flight = FALSE;
        }
    }
    int status = SHIM_DVC_ERROR;
    if (shim->clip_cached_len <= out_cap) {
        if (shim->clip_cached_len)
            memcpy(out_buf, shim->clip_cached_utf8, shim->clip_cached_len);
        *out_len = shim->clip_cached_len;
        *out_cached = cached;
        status = SHIM_OK;
    }
    LeaveCriticalSection(&shim->clip_lock);
    return status;
}

/* Offers UTF-8 text to the guest clipboard by announcing a text format list;
 * nothing is pasted. The guest pulls the data on demand. Previous clipboard
 * state survives a failed announcement untouched. */
int rdp_shim_clipboard_write(RdpShim *shim, const uint8_t *utf8, size_t utf8_len)
{
    if (utf8_len > CLIP_MAX_TEXT_BYTES || (!utf8 && utf8_len))
        return SHIM_DVC_ERROR;
    if (!rdp_shim_is_connected(shim))
        return SHIM_DISCONNECTED;
    EnterCriticalSection(&shim->clip_lock);
    if (!clip_usable(shim)) {
        LeaveCriticalSection(&shim->clip_lock);
        return SHIM_CLIPBOARD_DISABLED;
    }
    char *new_local = clip_dup(utf8, utf8_len);
    char *new_cached = clip_dup(utf8, utf8_len);
    size_t new_local_len = utf8_len;
    size_t new_cached_len = utf8_len;
    if (!new_local || !new_cached) {
        LeaveCriticalSection(&shim->clip_lock);
        clip_wipe(&new_local, &new_local_len);
        clip_wipe(&new_cached, &new_cached_len);
        return SHIM_CLIPBOARD_ERROR;
    }
    /* The guest may request data as soon as the format list is sent, so the
     * new text is offered first and the old text kept for rollback. */
    char *old_local = shim->clip_local_utf8;
    size_t old_local_len = shim->clip_local_len;
    shim->clip_local_utf8 = new_local;
    shim->clip_local_len = new_local_len;
    if (clip_announce(shim->cliprdr, TRUE) != CHANNEL_RC_OK) {
        shim->clip_local_utf8 = old_local;
        shim->clip_local_len = old_local_len;
        LeaveCriticalSection(&shim->clip_lock);
        clip_wipe(&new_local, &new_local_len);
        clip_wipe(&new_cached, &new_cached_len);
        return SHIM_CLIPBOARD_ERROR;
    }
    clip_wipe(&old_local, &old_local_len);
    clip_wipe(&shim->clip_cached_utf8, &shim->clip_cached_len);
    shim->clip_cached_utf8 = new_cached;
    shim->clip_cached_len = new_cached_len;
    shim->clip_remote_dirty = FALSE;
    ++shim->clip_gen;
    LeaveCriticalSection(&shim->clip_lock);
    return SHIM_OK;
}

void rdp_shim_disconnect_info(RdpShim *shim, uint32_t *error_info, uint32_t *last_error,
                              char *detail, size_t detail_len)
{
    EnterCriticalSection(&shim->mutex);
    if (error_info)
        *error_info = shim->disconnect_error_info;
    if (last_error)
        *last_error = shim->disconnect_last_error;
    if (detail && detail_len > 0) {
        if (shim->disconnect_detail[0]) {
            snprintf(detail, detail_len, "%s", shim->disconnect_detail);
        } else {
            detail[0] = '\0';
        }
    }
    LeaveCriticalSection(&shim->mutex);
}

uint64_t rdp_shim_dvc_epoch(RdpShim *shim, const char *channel_name)
{
    const int idx = dvc_slot_index(channel_name);
    if (idx < 0)
        return 0;
    DvcSlot *slot = &shim->dvc[idx];
    EnterCriticalSection(&slot->lock);
    const uint64_t epoch = slot->channel ? slot->epoch : 0;
    LeaveCriticalSection(&slot->lock);
    return epoch;
}

void rdp_shim_dvc_sync_epoch(RdpShim *shim, const char *channel_name, uint64_t expected_epoch,
                             uint64_t new_epoch)
{
    const int idx = dvc_slot_index(channel_name);
    if (idx < 0 || new_epoch == 0 || new_epoch == expected_epoch)
        return;
    DvcSlot *slot = &shim->dvc[idx];
    EnterCriticalSection(&slot->lock);
    if (slot->channel && slot->epoch == expected_epoch)
        slot->epoch = new_epoch;
    LeaveCriticalSection(&slot->lock);
}

int rdp_shim_dvc_call(RdpShim *shim, const char *channel_name, const uint8_t *req_json,
                      size_t req_len, uint8_t *out_buf, size_t out_cap, size_t *out_len,
                      uint32_t timeout_ms)
{
    const int idx = dvc_slot_index(channel_name);
    if (idx < 0 || !req_json || req_len == 0 || req_len > DVC_MAX_FRAME_BYTES || !out_buf || !out_len)
        return SHIM_DVC_ERROR;

    DvcSlot *slot = &shim->dvc[idx];
    EnterCriticalSection(&slot->call_lock);

    EnterCriticalSection(&slot->lock);
    IWTSVirtualChannel *channel = slot->channel;
    if (!channel) {
        LeaveCriticalSection(&slot->lock);
        LeaveCriticalSection(&slot->call_lock);
        return SHIM_DVC_NOT_CONNECTED;
    }
    free(slot->reply_buf);
    slot->reply_buf = NULL;
    slot->reply_len = 0;
    slot->reply_ready = FALSE;
    ResetEvent(slot->reply_event);
    LeaveCriticalSection(&slot->lock);

    uint8_t *frame = malloc(4u + req_len);
    if (!frame) {
        LeaveCriticalSection(&slot->call_lock);
        return SHIM_DVC_ERROR;
    }
    const uint32_t le_len = (uint32_t)req_len;
    frame[0] = (uint8_t)(le_len & 0xffu);
    frame[1] = (uint8_t)((le_len >> 8) & 0xffu);
    frame[2] = (uint8_t)((le_len >> 16) & 0xffu);
    frame[3] = (uint8_t)((le_len >> 24) & 0xffu);
    memcpy(frame + 4u, req_json, req_len);

    const UINT write_rc = channel->Write(channel, (ULONG)(4u + req_len), frame, NULL);
    free(frame);
    if (write_rc != CHANNEL_RC_OK) {
        LeaveCriticalSection(&slot->call_lock);
        return SHIM_DVC_ERROR;
    }

    HANDLE waits[2] = { slot->reply_event, shim->stop };
    const DWORD wait_rc = WaitForMultipleObjects(2, waits, FALSE, timeout_ms ? timeout_ms : 15000u);

    int status = SHIM_DVC_TIMEOUT;
    if (wait_rc == WAIT_OBJECT_0) {
        EnterCriticalSection(&slot->lock);
        if (slot->reply_ready && slot->reply_buf && slot->reply_len <= out_cap) {
            memcpy(out_buf, slot->reply_buf, slot->reply_len);
            *out_len = slot->reply_len;
            status = SHIM_OK;
        } else if (!slot->channel) {
            status = SHIM_DVC_NOT_CONNECTED;
        } else {
            status = SHIM_DVC_ERROR;
        }
        free(slot->reply_buf);
        slot->reply_buf = NULL;
        slot->reply_len = 0;
        slot->reply_ready = FALSE;
        LeaveCriticalSection(&slot->lock);
    } else if (wait_rc == WAIT_OBJECT_0 + 1) {
        status = SHIM_DISCONNECTED;
    }

    LeaveCriticalSection(&slot->call_lock);
    return status;
}

void rdp_shim_disconnect(RdpShim *shim)
{
    freerdp *instance = shim->context.instance;
    SetEvent(shim->stop);
    WaitForSingleObject(shim->pump, INFINITE);
    CloseHandle(shim->pump);
    (void)freerdp_disconnect(instance);
    CloseHandle(shim->stop);
    clip_release(shim);
    for (size_t i = 0; i < DVC_CHANNEL_COUNT; ++i) {
        if (shim->dvc[i].reply_event)
            CloseHandle(shim->dvc[i].reply_event);
        free(shim->dvc[i].rx_buf);
        free(shim->dvc[i].reply_buf);
        DeleteCriticalSection(&shim->dvc[i].call_lock);
        DeleteCriticalSection(&shim->dvc[i].lock);
    }
    DeleteCriticalSection(&shim->mutex);
    freerdp_context_free(instance);
    freerdp_free(instance);
}
