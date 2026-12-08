/* Native compositor input for GTK rows without AT-SPI activation/focus.
 * Wire signatures from wlr-virtual-pointer-unstable-v1 (version 1).
 * No application state is injected; only ordinary pointer button events.
 */
#include <wayland-client.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include <time.h>
#include <stdlib.h>
#include <unistd.h>

static const struct wl_message pointer_requests[] = {
    {"motion", "uff", NULL}, {"motion_absolute", "uuuuu", NULL},
    {"button", "uuu", NULL}, {"axis", "uuf", NULL}, {"frame", "", NULL},
    {"axis_source", "u", NULL}, {"axis_stop", "uu", NULL},
    {"axis_discrete", "uufi", NULL}, {"destroy", "", NULL},
};
static const struct wl_interface pointer_interface = {
    "zwlr_virtual_pointer_v1", 1, 9, pointer_requests, 0, NULL
};
static const struct wl_interface *create_types[] = {&wl_seat_interface, &pointer_interface};
static const struct wl_message manager_requests[] = {
    {"create_virtual_pointer", "?on", create_types}, {"destroy", "", NULL}
};
static const struct wl_interface manager_interface = {
    "zwlr_virtual_pointer_manager_v1", 1, 2, manager_requests, 0, NULL
};
static struct wl_proxy *manager;
static void global(void *data, struct wl_registry *registry, uint32_t name,
                   const char *interface, uint32_t version) {
    (void)data; (void)version;
    if (!strcmp(interface, manager_interface.name))
        manager = wl_registry_bind(registry, name, &manager_interface, 1);
}
static void removed(void *data, struct wl_registry *registry, uint32_t name) {
    (void)data; (void)registry; (void)name;
}
int main(int argc, char **argv) {
    if (argc != 6) { fputs("Expected button x y width height\n", stderr); return 1; }
    uint32_t button = (uint32_t)strtoul(argv[1], NULL, 10);
    struct wl_display *display = wl_display_connect(NULL);
    if (!display) { perror("Wayland connection"); return 1; }
    struct wl_registry *registry = wl_display_get_registry(display);
    const struct wl_registry_listener listener = {global, removed};
    wl_registry_add_listener(registry, &listener, NULL);
    if (wl_display_roundtrip(display) < 0 || !manager) {
        fputs("Native virtual pointer protocol unavailable\n", stderr); return 1;
    }
    struct wl_proxy *pointer = wl_proxy_marshal_flags(manager, 0, &pointer_interface,
        1, 0, NULL, NULL);
    struct timespec now;
    clock_gettime(CLOCK_MONOTONIC, &now);
    uint32_t ms = (uint32_t)(now.tv_sec * 1000 + now.tv_nsec / 1000000);
    /* Position this device explicitly before its button events. */
    wl_proxy_marshal(pointer, 1, ms, (uint32_t)strtoul(argv[2], NULL, 10),
        (uint32_t)strtoul(argv[3], NULL, 10), (uint32_t)strtoul(argv[4], NULL, 10),
        (uint32_t)strtoul(argv[5], NULL, 10));
    wl_proxy_marshal(pointer, 4);
    wl_display_roundtrip(display);
    /* A compositor roundtrip does not wait for the application's enter event. */
    usleep(50000);
    wl_proxy_marshal(pointer, 2, ms, button, 1u);
    wl_proxy_marshal(pointer, 4);
    wl_display_roundtrip(display);
    usleep(30000);
    wl_proxy_marshal(pointer, 2, ms + 30, button, 0u);
    wl_proxy_marshal(pointer, 4);
    int result = wl_display_roundtrip(display);
    /* Keep the device alive while the application consumes the release. */
    usleep(50000);
    wl_proxy_marshal_flags(pointer, 8, NULL, 1, WL_MARSHAL_FLAG_DESTROY);
    wl_proxy_marshal_flags(manager, 1, NULL, 1, WL_MARSHAL_FLAG_DESTROY);
    wl_registry_destroy(registry);
    wl_display_disconnect(display);
    return result < 0;
}
