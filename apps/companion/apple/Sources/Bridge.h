#include <stdbool.h>
#include <stdint.h>
#include <stddef.h>
bool fm_pairing_identity(const uint8_t *secret, uint8_t *out);
// Positive module width including the quiet zone. Negative results are input errors.
int32_t fm_pairing_qr(const uint8_t *ssid, size_t ssid_len, const uint8_t *password,
                      size_t password_len, const uint8_t *secret, uint8_t *out, size_t capacity);
typedef struct { uint8_t *data; size_t length; } FMBytes;
// Host-order IPv4. Always release the UTF-8 response with fm_release.
bool fm_check_remote(uint32_t wifi, FMBytes *reply);
void *fm_new(bool studio);
void fm_free(void *app);
void fm_thumbnail_folder(const void *app, const char *folder);
FMBytes fm_update(const void *app, const uint8_t *input, size_t length);
FMBytes fm_resolve(const void *app, uint32_t request, const uint8_t *input, size_t length);
FMBytes fm_view(const void *app);
FMBytes fm_closest(const void *app, double time);
void fm_release(FMBytes bytes);
void fm_restore_history(const void *app, const char *folder, const char *retry,
                        bool (*exists)(const char *asset));
bool fm_prepare_photo(void *publication, const char *asset, bool tagged);
// Zero selects the camera port. Test peers can specify a loopback-only port.
void *fm_receiver_new(uint16_t loopback_port);
void fm_receiver_stop(const void *receiver);
void fm_receiver_free(void *receiver);
void fm_receive(const void *app, const void *receiver, const char *folder, const char *name,
                const char *camera, const uint8_t guid[16], const uint8_t *key,
                const char *address, bool trace, void *context,
                bool (*callback)(void *, const uint8_t *, size_t, void *publication));
bool fm_gallery_action(const void *receiver, const uint8_t *input, size_t length);
void *fm_record_new(void);
bool fm_record_command(const void *handle, const uint8_t *input, size_t length);
void fm_record_stop(const void *handle);
void fm_record_free(void *handle);
void fm_record_start(const void *handle, uint8_t transport, bool has_wifi, uint32_t wifi,
                     const char *destination, const char *camera, const char *address,
                     const uint8_t guid[16], void *context,
                     void (*on_frame)(void *, const uint8_t *, size_t),
                     void (*on_state)(void *, const uint8_t *, size_t));

// ImageCaptureCore owns the session. Run on a serial worker, carrying next_id
// across calls. All pointers are borrowed only for the synchronous call.
// Submit calls fm_ic_reply once before returning, or returns without a reply
// on disconnection or timeout. Never pass exchange to an asynchronous handler.
typedef void (*FMICSubmit)(void *context, const uint8_t *command, size_t command_len,
                           const uint8_t *out_data, size_t out_len, size_t limit, void *exchange);
void fm_ic_reply(void *exchange, const uint8_t *data, size_t length,
                 const uint8_t *response, size_t response_len);
bool fm_ic_run(void *context, FMICSubmit submit, uint32_t *next_id,
               const uint8_t *request, size_t request_len,
               const uint8_t *raf, size_t raf_len, FMBytes *result);
FMBytes fm_ic_event(const uint8_t *packet, size_t length);
