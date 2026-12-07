/* SPDX-License-Identifier: MIT
 * Native GIO adapter delegating unrelated storage monitoring to GVfs.
 */
#include <gio/gio.h>
#include <gmodule.h>
#include <gio/gunixmounts.h>
#include <string.h>

#define DRIVE_PATH "/io/github/syncjetty/Drives"
#define DRIVE_INTERFACE "io.github.syncjetty.Drives1"

typedef struct {
    GObject parent;
    gchar *account_id;
    gchar *name;
    gchar *uuid;
    gchar *icon;
    guint64 mount_id;
    GFile *root;
    GDBusConnection *connection;
    gchar *owner;
    gboolean active;
} SyncjettyMount;
typedef GObjectClass SyncjettyMountClass;
typedef struct {
    GVolumeMonitor parent;
    GHashTable *mounts;
    GHashTable *shadowed;
    GDBusConnection *connection;
    GCancellable *cancellable;
    gchar *bus_name;
    gchar *owner;
    GWeakRef union_monitor;
    guint watcher;
    guint timer;
    guint64 revision;
    gboolean pending;
    gboolean reconciling;
    gboolean disposed;
} SyncjettyMonitor;
typedef GVolumeMonitorClass SyncjettyMonitorClass;

static void mount_iface_init(GMountIface *iface);
G_DEFINE_DYNAMIC_TYPE_EXTENDED(SyncjettyMount, syncjetty_mount, G_TYPE_OBJECT, 0,
    G_IMPLEMENT_INTERFACE_DYNAMIC(G_TYPE_MOUNT, mount_iface_init))
G_DEFINE_DYNAMIC_TYPE(SyncjettyMonitor, syncjetty_monitor, G_TYPE_VOLUME_MONITOR)

static gchar *surface_name(void);

static GFile *mount_root(GMount *mount)
{
    return g_object_ref(((SyncjettyMount *)mount)->root);
}

static gchar *mount_name(GMount *mount)
{
    return g_strdup(((SyncjettyMount *)mount)->name);
}

static gchar *mount_uuid(GMount *mount)
{
    return g_strdup(((SyncjettyMount *)mount)->uuid);
}

static GIcon *mount_icon(GMount *mount)
{
    return g_themed_icon_new(((SyncjettyMount *)mount)->icon);
}

static GVolume *mount_volume(GMount *mount)
{
    (void)mount;
    return NULL;
}

static GDrive *mount_drive(GMount *mount)
{
    (void)mount;
    return NULL;
}

static gboolean mount_can_unmount(GMount *mount)
{
    return ((SyncjettyMount *)mount)->active;
}

static gboolean mount_can_eject(GMount *mount)
{
    (void)mount;
    return FALSE;
}

static const gchar *mount_sort_key(GMount *mount)
{
    return ((SyncjettyMount *)mount)->uuid;
}

static void unmount_done(GObject *source, GAsyncResult *result, gpointer data)
{
    GTask *task = data;
    GError *error = NULL;
    GVariant *reply = g_dbus_connection_call_finish(G_DBUS_CONNECTION(source), result, &error);
    if (reply == NULL)
        g_task_return_error(task, error);
    else {
        g_variant_unref(reply);
        g_task_return_boolean(task, TRUE);
    }
    g_object_unref(task);
}

static void mount_unmount_with_operation(GMount *mount, GMountUnmountFlags flags,
    GMountOperation *operation, GCancellable *cancellable,
    GAsyncReadyCallback callback, gpointer data)
{
    SyncjettyMount *self = (SyncjettyMount *)mount;
    GTask *task = g_task_new(mount, cancellable, callback, data);
    (void)operation;
    /* Do not report cancellation after the engine has acknowledged a completed
     * unmount. Before acknowledgement a cancelled request is not success. */
    g_task_set_check_cancellable(task, FALSE);
    if (flags != G_MOUNT_UNMOUNT_NONE) {
        g_task_return_new_error(task, G_IO_ERROR, G_IO_ERROR_NOT_SUPPORTED,
            "Syncjetty never force-unmounts a streamed drive");
        g_object_unref(task);
        return;
    }
    if (!self->active) {
        g_task_return_new_error(task, G_IO_ERROR, G_IO_ERROR_NOT_MOUNTED,
            "This Syncjetty mount session is no longer available");
        g_object_unref(task);
        return;
    }
    /* Address the unique owner that supplied this mount, never its replacement.
     * The engine additionally fences the stable account ID with its session token. */
    g_dbus_connection_call(self->connection, self->owner, DRIVE_PATH, DRIVE_INTERFACE,
        "Unmount", g_variant_new("(st)", self->account_id, self->mount_id),
        G_VARIANT_TYPE_UNIT, G_DBUS_CALL_FLAGS_NO_AUTO_START, -1,
        cancellable, unmount_done, task);
}

static void mount_unmount(GMount *mount, GMountUnmountFlags flags,
    GCancellable *cancellable, GAsyncReadyCallback callback, gpointer data)
{
    mount_unmount_with_operation(mount, flags, NULL, cancellable, callback, data);
}

static gboolean mount_unmount_finish(GMount *mount, GAsyncResult *result, GError **error)
{
    g_return_val_if_fail(g_task_is_valid(result, mount), FALSE);
    return g_task_propagate_boolean(G_TASK(result), error);
}

static void mount_iface_init(GMountIface *iface)
{
    iface->get_root = mount_root;
    iface->get_default_location = mount_root;
    iface->get_name = mount_name;
    iface->get_uuid = mount_uuid;
    iface->get_icon = mount_icon;
    iface->get_symbolic_icon = mount_icon;
    iface->get_volume = mount_volume;
    iface->get_drive = mount_drive;
    iface->get_sort_key = mount_sort_key;
    iface->can_unmount = mount_can_unmount;
    iface->can_eject = mount_can_eject;
    iface->unmount = mount_unmount;
    iface->unmount_finish = mount_unmount_finish;
    iface->unmount_with_operation = mount_unmount_with_operation;
    iface->unmount_with_operation_finish = mount_unmount_finish;
}

static void syncjetty_mount_finalize(GObject *object)
{
    SyncjettyMount *self = (SyncjettyMount *)object;
    g_free(self->account_id);
    g_free(self->name);
    g_free(self->uuid);
    g_free(self->icon);
    g_free(self->owner);
    g_clear_object(&self->root);
    g_clear_object(&self->connection);
    G_OBJECT_CLASS(syncjetty_mount_parent_class)->finalize(object);
}

static void syncjetty_mount_class_init(SyncjettyMountClass *klass)
{
    G_OBJECT_CLASS(klass)->finalize = syncjetty_mount_finalize;
}

static void syncjetty_mount_class_finalize(SyncjettyMountClass *klass)
{
    (void)klass;
}

static void syncjetty_mount_init(SyncjettyMount *self)
{
    (void)self;
}

/* Timers and D-Bus watches must not keep the monitor alive. Outstanding async
 * calls may outlive it and obtain a reference only while applying their result. */
typedef struct {
    GWeakRef monitor;
    guint64 revision;
    gpointer type_class;
} MonitorRef;

static MonitorRef *monitor_ref_new(SyncjettyMonitor *self)
{
    MonitorRef *ref = g_new0(MonitorRef, 1);
    ref->type_class = g_type_class_ref(syncjetty_monitor_get_type());
    g_weak_ref_init(&ref->monitor, self);
    ref->revision = self->revision;
    return ref;
}

static void monitor_ref_free(gpointer data)
{
    MonitorRef *ref = data;
    gpointer type_class = ref->type_class;
    g_weak_ref_clear(&ref->monitor);
    g_free(ref);
    g_type_class_unref(type_class);
}

static void mount_changed(SyncjettyMonitor *self, GMount *mount)
{
    g_signal_emit_by_name(mount, "changed");
    g_signal_emit_by_name(self, "mount-changed", mount);
}

static void reconcile_shadows(SyncjettyMonitor *self)
{
    GVolumeMonitor *monitor;
    GHashTable *wanted;
    GHashTableIter iter;
    gpointer key;
    GList *mounts;
    if (self->reconciling || self->disposed)
        return;
    monitor = g_weak_ref_get(&self->union_monitor);
    if (monitor == NULL)
        return;
    self->reconciling = TRUE;
    wanted = g_hash_table_new(g_direct_hash, g_direct_equal);
    mounts = g_volume_monitor_get_mounts(monitor);
    for (GList *item = mounts; item != NULL; item = item->next) {
        GMount *native = item->data;
        GFile *root;
        if (G_TYPE_CHECK_INSTANCE_TYPE(native, syncjetty_mount_get_type()))
            continue;
        root = g_mount_get_root(native);
        if (g_file_is_native(root)) {
            GHashTableIter owned;
            gpointer value;
            g_hash_table_iter_init(&owned, self->mounts);
            while (g_hash_table_iter_next(&owned, NULL, &value)) {
                if (g_file_equal(root, ((SyncjettyMount *)value)->root)) {
                    g_hash_table_add(wanted, native);
                    break;
                }
            }
        }
        g_object_unref(root);
    }
    g_hash_table_iter_init(&iter, self->shadowed);
    while (g_hash_table_iter_next(&iter, &key, NULL)) {
        if (!g_hash_table_contains(wanted, key)) {
            /* Hold the object across removal of our shadow ownership. */
            g_object_ref(key);
            g_mount_unshadow(key);
            g_hash_table_iter_remove(&iter);
            mount_changed(self, key);
            g_object_unref(key);
        }
    }
    g_hash_table_iter_init(&iter, wanted);
    while (g_hash_table_iter_next(&iter, &key, NULL)) {
        if (!g_hash_table_contains(self->shadowed, key)) {
            g_hash_table_add(self->shadowed, g_object_ref(key));
            g_mount_shadow(key);
            mount_changed(self, key);
        }
    }
    g_hash_table_unref(wanted);
    g_list_free_full(mounts, g_object_unref);
    self->reconciling = FALSE;
    g_object_unref(monitor);
}

static void native_mount_changed(GVolumeMonitor *monitor, GMount *mount, gpointer data)
{
    (void)monitor;
    (void)mount;
    reconcile_shadows(data);
}

static void remove_mount(SyncjettyMonitor *self, SyncjettyMount *mount)
{
    g_object_ref(mount);
    mount->active = FALSE;
    g_hash_table_remove(self->mounts, mount->account_id);
    g_signal_emit_by_name(mount, "unmounted");
    g_signal_emit_by_name(self, "mount-removed", mount);
    g_object_unref(mount);
}

static void clear_mounts(SyncjettyMonitor *self)
{
    GList *mounts = g_hash_table_get_values(self->mounts);
    for (GList *item = mounts; item != NULL; item = item->next)
        remove_mount(self, item->data);
    g_list_free(mounts);
    reconcile_shadows(self);
}

static void apply_mounts(SyncjettyMonitor *self, GVariant *reply)
{
    GVariantIter *records;
    const gchar *id, *email, *uri, *icon;
    guint64 mount_id;
    GHashTable *seen = g_hash_table_new_full(g_str_hash, g_str_equal, g_free, NULL);
    g_variant_get(reply, "(a(sstss))", &records);
    while (g_variant_iter_loop(records, "(&s&st&s&s)", &id, &email, &mount_id, &uri, &icon)) {
        GFile *root = g_file_new_for_uri(uri);
        SyncjettyMount *mount = g_hash_table_lookup(self->mounts, id);
        gchar *name;
        /* The adapter represents existing native FUSE roots, not remote schemes. */
        if (!g_file_is_native(root) || mount_id == 0 || *id == '\0' ||
            g_hash_table_contains(seen, id)) {
            g_object_unref(root);
            continue;
        }
        g_hash_table_add(seen, g_strdup(id));
        if (mount != NULL && (mount->mount_id != mount_id ||
            !g_file_equal(mount->root, root))) {
            remove_mount(self, mount);
            mount = NULL;
        }
        name = g_strdup_printf("Google Drive — %s", email);
        if (mount == NULL) {
            mount = g_object_new(syncjetty_mount_get_type(), NULL);
            mount->account_id = g_strdup(id);
            mount->mount_id = mount_id;
            mount->uuid = g_strdup_printf("syncjetty:%s", id);
            mount->name = name;
            mount->icon = g_strdup(*icon ? icon : "folder-remote-symbolic");
            mount->root = g_object_ref(root);
            mount->connection = g_object_ref(self->connection);
            mount->owner = g_strdup(self->owner);
            mount->active = TRUE;
            g_hash_table_insert(self->mounts, g_strdup(id), mount);
            reconcile_shadows(self);
            g_signal_emit_by_name(self, "mount-added", mount);
        } else {
            const gchar *effective_icon = *icon ? icon : "folder-remote-symbolic";
            gboolean changed = g_strcmp0(mount->name, name) != 0 ||
                g_strcmp0(mount->icon, effective_icon) != 0;
            g_free(mount->name);
            mount->name = name;
            if (changed) {
                g_free(mount->icon);
                mount->icon = g_strdup(effective_icon);
                mount_changed(self, G_MOUNT(mount));
            }
        }
        g_object_unref(root);
    }
    g_variant_iter_free(records);
    GList *existing = g_hash_table_get_values(self->mounts);
    for (GList *item = existing; item != NULL; item = item->next) {
        SyncjettyMount *mount = item->data;
        if (!g_hash_table_contains(seen, mount->account_id))
            remove_mount(self, mount);
    }
    g_list_free(existing);
    g_hash_table_unref(seen);
    reconcile_shadows(self);
}

static void refresh_done(GObject *source, GAsyncResult *result, gpointer data)
{
    MonitorRef *ref = data;
    SyncjettyMonitor *self = g_weak_ref_get(&ref->monitor);
    GError *error = NULL;
    GVariant *reply = g_dbus_connection_call_finish(G_DBUS_CONNECTION(source), result, &error);
    if (self != NULL) {
        if (!self->disposed && self->revision == ref->revision) {
            self->pending = FALSE;
            if (reply != NULL)
                apply_mounts(self, reply);
            /* A timeout is not evidence that any filesystem unmounted. Keep
             * the last confirmed sessions; owner loss clears them separately. */
        }
        g_object_unref(self);
    }
    g_clear_pointer(&reply, g_variant_unref);
    g_clear_error(&error);
    monitor_ref_free(ref);
}

static void refresh(SyncjettyMonitor *self)
{
    if (self->pending || self->owner == NULL || self->disposed)
        return;
    self->pending = TRUE;
    g_dbus_connection_call(self->connection, self->owner, DRIVE_PATH, DRIVE_INTERFACE,
        "ListMounts", NULL, G_VARIANT_TYPE("(a(sstss))"),
        G_DBUS_CALL_FLAGS_NO_AUTO_START, 5000, self->cancellable,
        refresh_done, monitor_ref_new(self));
}

static gboolean poll_mounts(gpointer data)
{
    MonitorRef *ref = data;
    SyncjettyMonitor *self = g_weak_ref_get(&ref->monitor);
    GVolumeMonitor *monitor;
    if (self == NULL)
        return G_SOURCE_REMOVE;
    /* Defer union lookup until its constructor has finished. */
    monitor = g_weak_ref_get(&self->union_monitor);
    if (monitor == NULL) {
        monitor = g_volume_monitor_get();
        g_weak_ref_set(&self->union_monitor, monitor);
        g_signal_connect_object(monitor, "mount-added", G_CALLBACK(native_mount_changed), self, 0);
        g_signal_connect_object(monitor, "mount-removed", G_CALLBACK(native_mount_changed), self, 0);
        g_signal_connect_object(monitor, "mount-changed", G_CALLBACK(native_mount_changed), self, 0);
    }
    g_object_unref(monitor);
    reconcile_shadows(self);
    refresh(self);
    g_object_unref(self);
    return G_SOURCE_CONTINUE;
}

static void owner_appeared(GDBusConnection *connection, const gchar *name,
    const gchar *owner, gpointer data)
{
    MonitorRef *ref = data;
    SyncjettyMonitor *self = g_weak_ref_get(&ref->monitor);
    (void)name;
    if (self == NULL)
        return;
    self->revision++;
    self->pending = FALSE;
    clear_mounts(self);
    g_set_object(&self->connection, connection);
    g_free(self->owner);
    self->owner = g_strdup(owner);
    refresh(self);
    g_object_unref(self);
}

static void owner_vanished(GDBusConnection *connection, const gchar *name, gpointer data)
{
    MonitorRef *ref = data;
    SyncjettyMonitor *self = g_weak_ref_get(&ref->monitor);
    (void)connection;
    (void)name;
    if (self == NULL)
        return;
    self->revision++;
    self->pending = FALSE;
    g_clear_pointer(&self->owner, g_free);
    g_clear_object(&self->connection);
    clear_mounts(self);
    g_object_unref(self);
}

static GList *monitor_mounts(GVolumeMonitor *monitor)
{
    GList *mounts = g_hash_table_get_values(((SyncjettyMonitor *)monitor)->mounts);
    for (GList *item = mounts; item != NULL; item = item->next)
        g_object_ref(item->data);
    return mounts;
}
static GList *monitor_empty_list(GVolumeMonitor *monitor)
{
    (void)monitor;
    return NULL;
}

static GMount *monitor_mount_for_uuid(GVolumeMonitor *monitor, const gchar *uuid)
{
    GHashTableIter iter;
    gpointer value;
    g_hash_table_iter_init(&iter, ((SyncjettyMonitor *)monitor)->mounts);
    while (g_hash_table_iter_next(&iter, NULL, &value)) {
        SyncjettyMount *mount = value;
        if (g_strcmp0(mount->uuid, uuid) == 0)
            return G_MOUNT(g_object_ref(mount));
    }
    return NULL;
}

static GVolume *monitor_volume_for_uuid(GVolumeMonitor *monitor, const gchar *uuid)
{
    (void)monitor;
    (void)uuid;
    return NULL;
}

static gboolean monitor_supported(void)
{
    return TRUE;
}

static void syncjetty_monitor_dispose(GObject *object)
{
    SyncjettyMonitor *self = (SyncjettyMonitor *)object;
    if (!self->disposed) {
        self->disposed = TRUE;
        self->revision++;
        if (self->timer != 0) {
            g_source_remove(self->timer);
            self->timer = 0;
        }
        if (self->watcher != 0) {
            g_bus_unwatch_name(self->watcher);
            self->watcher = 0;
        }
        g_cancellable_cancel(self->cancellable);
        /* Every shadow increment is owned by this monitor, not by the mount. */
        GHashTableIter iter;
        gpointer key;
        self->reconciling = TRUE;
        g_hash_table_iter_init(&iter, self->shadowed);
        while (g_hash_table_iter_next(&iter, &key, NULL)) {
            g_mount_unshadow(key);
            mount_changed(self, key);
        }
        g_hash_table_remove_all(self->shadowed);
        GHashTableIter mounts;
        gpointer value;
        g_hash_table_iter_init(&mounts, self->mounts);
        while (g_hash_table_iter_next(&mounts, NULL, &value))
            ((SyncjettyMount *)value)->active = FALSE;
        g_hash_table_remove_all(self->mounts);
        g_clear_object(&self->connection);
        g_clear_object(&self->cancellable);
    }
    G_OBJECT_CLASS(syncjetty_monitor_parent_class)->dispose(object);
}

static void syncjetty_monitor_finalize(GObject *object)
{
    SyncjettyMonitor *self = (SyncjettyMonitor *)object;
    g_hash_table_unref(self->mounts);
    g_hash_table_unref(self->shadowed);
    g_weak_ref_clear(&self->union_monitor);
    g_free(self->owner);
    g_free(self->bus_name);
    G_OBJECT_CLASS(syncjetty_monitor_parent_class)->finalize(object);
}

static void syncjetty_monitor_class_init(SyncjettyMonitorClass *klass)
{
    GObjectClass *object_class = G_OBJECT_CLASS(klass);
    object_class->dispose = syncjetty_monitor_dispose;
    object_class->finalize = syncjetty_monitor_finalize;
    klass->is_supported = monitor_supported;
    klass->get_mounts = monitor_mounts;
    klass->get_volumes = monitor_empty_list;
    klass->get_connected_drives = monitor_empty_list;
    klass->get_mount_for_uuid = monitor_mount_for_uuid;
    klass->get_volume_for_uuid = monitor_volume_for_uuid;
}

static void syncjetty_monitor_class_finalize(SyncjettyMonitorClass *klass)
{
    (void)klass;
}

static void syncjetty_monitor_init(SyncjettyMonitor *self)
{
    self->bus_name = surface_name();
    self->mounts = g_hash_table_new_full(g_str_hash, g_str_equal, g_free, g_object_unref);
    self->shadowed = g_hash_table_new_full(g_direct_hash, g_direct_equal, g_object_unref, NULL);
    g_weak_ref_init(&self->union_monitor, NULL);
    self->cancellable = g_cancellable_new();
    self->watcher = g_bus_watch_name(G_BUS_TYPE_SESSION, self->bus_name,
        G_BUS_NAME_WATCHER_FLAGS_NONE, owner_appeared, owner_vanished,
        monitor_ref_new(self), monitor_ref_free);
    self->timer = g_timeout_add_seconds_full(G_PRIORITY_DEFAULT, 1, poll_mounts,
        monitor_ref_new(self), monitor_ref_free);
}

/* The native adapter below owns this internal account monitor. */

G_MODULE_EXPORT void g_io_module_unload(GIOModule *module)
{
    (void)module;
}

/* Module entry points follow the native adapter. */

typedef struct {
    GNativeVolumeMonitor parent;
    GVolumeMonitor *delegate;
    GVolumeMonitor *accounts;
    GHashTable *owned_native;
} SyncjettyNative;
typedef GNativeVolumeMonitorClass SyncjettyNativeClass;
G_DEFINE_DYNAMIC_TYPE(SyncjettyNative, syncjetty_native, G_TYPE_NATIVE_VOLUME_MONITOR)

static GNativeVolumeMonitorClass *delegate_class;
static gsize delegate_selected;

static gchar *surface_name(void)
{
    GChecksum *hash = g_checksum_new(G_CHECKSUM_SHA256);
    const gchar *variables[] = { "XDG_RUNTIME_DIR", "XDG_STATE_HOME" };
    for (guint i = 0; i < G_N_ELEMENTS(variables); i++) {
        const gchar *value = g_getenv(variables[i]);
        gsize length = value == NULL ? 0 : strlen(value);
        guint64 encoded = GUINT64_TO_LE((guint64)length);
        g_checksum_update(hash, (const guchar *)&encoded, sizeof(encoded));
        if (length != 0)
            g_checksum_update(hash, (const guchar *)value, length);
    }
    gchar *name = g_strconcat("io.github.syncjetty.Drives.s", g_checksum_get_string(hash), NULL);
    g_checksum_free(hash);
    return name;
}

static GNativeVolumeMonitorClass *select_delegate(void)
{
    if (g_once_init_enter(&delegate_selected)) {
        GIOExtensionPoint *point = g_io_extension_point_lookup(G_NATIVE_VOLUME_MONITOR_EXTENSION_POINT_NAME);
        for (GList *item = g_io_extension_point_get_extensions(point); item != NULL; item = item->next) {
            GIOExtension *extension = item->data;
            GVolumeMonitorClass *klass;
            if (g_io_extension_get_type(extension) == syncjetty_native_get_type())
                continue;
            klass = G_VOLUME_MONITOR_CLASS(g_io_extension_ref_class(extension));
            if (klass->is_supported == NULL || klass->is_supported()) {
                /* Retain the selected dynamic class as long as static dispatch
                 * can reach it, exactly as GIO's native selection does. */
                delegate_class = G_NATIVE_VOLUME_MONITOR_CLASS(klass);
                break;
            }
            g_type_class_unref(klass);
        }
        g_once_init_leave(&delegate_selected, 1);
    }
    return delegate_class;
}

static gboolean native_supported(void)
{
    return select_delegate() != NULL;
}

/* Account FUSE mounts must never escape as directly-unmountable native objects,
 * including before the first engine projection and during service outages.
 * Retain ownership across kernel removal so the delegate's removal event is
 * filtered even after its mount-table entry has disappeared. */
static gboolean native_owned_mount(SyncjettyNative *self, GMount *mount)
{
    GFile *root;
    gchar *path;
    GUnixMountEntry *entry;
    gboolean owned;
    if (g_hash_table_contains(self->owned_native, mount))
        return TRUE;
    root = g_mount_get_root(mount);
    path = g_file_is_native(root) ? g_file_get_path(root) : NULL;
    g_object_unref(root);
    if (path == NULL)
        return FALSE;
    entry = g_unix_mount_entry_at(path, NULL);
    g_free(path);
    owned = entry != NULL &&
        g_strcmp0(g_unix_mount_entry_get_device_path(entry), "syncjetty") == 0;
    if (entry != NULL)
        g_unix_mount_entry_free(entry);
    if (owned)
        g_hash_table_add(self->owned_native, g_object_ref(mount));
    return owned;
}

static void forward_mount(GVolumeMonitor *source, GMount *mount, gpointer data)
{
    SyncjettyNative *self = data;
    GSignalInvocationHint *hint = g_signal_get_invocation_hint(source);
    const gchar *signal = g_signal_name(hint->signal_id);
    if (source == self->delegate && native_owned_mount(self, mount)) {
        if (g_str_equal(signal, "mount-removed"))
            g_hash_table_remove(self->owned_native, mount);
        return;
    }
    g_signal_emit_by_name(self, signal, mount);
}

static void forward_volume(GVolumeMonitor *source, GVolume *volume, gpointer data)
{
    GSignalInvocationHint *hint = g_signal_get_invocation_hint(source);
    g_signal_emit_by_name(data, g_signal_name(hint->signal_id), volume);
}

static void forward_drive(GVolumeMonitor *source, GDrive *drive, gpointer data)
{
    GSignalInvocationHint *hint = g_signal_get_invocation_hint(source);
    g_signal_emit_by_name(data, g_signal_name(hint->signal_id), drive);
}

static GList *native_mounts(GVolumeMonitor *monitor)
{
    SyncjettyNative *self = (SyncjettyNative *)monitor;
    GList *native = g_volume_monitor_get_mounts(self->delegate);
    GList *item = native;
    while (item != NULL) {
        GList *next = item->next;
        if (native_owned_mount(self, item->data)) {
            g_object_unref(item->data);
            native = g_list_delete_link(native, item);
        }
        item = next;
    }
    return g_list_concat(g_volume_monitor_get_mounts(self->accounts), native);
}

static GList *native_volumes(GVolumeMonitor *monitor)
{
    return g_volume_monitor_get_volumes(((SyncjettyNative *)monitor)->delegate);
}

static GList *native_drives(GVolumeMonitor *monitor)
{
    return g_volume_monitor_get_connected_drives(((SyncjettyNative *)monitor)->delegate);
}

static GMount *native_mount_uuid(GVolumeMonitor *monitor, const gchar *uuid)
{
    SyncjettyNative *self = (SyncjettyNative *)monitor;
    GMount *mount = g_volume_monitor_get_mount_for_uuid(self->accounts, uuid);
    if (mount != NULL)
        return mount;
    mount = g_volume_monitor_get_mount_for_uuid(self->delegate, uuid);
    if (mount != NULL && native_owned_mount(self, mount))
        g_clear_object(&mount);
    return mount;
}

static GVolume *native_volume_uuid(GVolumeMonitor *monitor, const gchar *uuid)
{
    return g_volume_monitor_get_volume_for_uuid(((SyncjettyNative *)monitor)->delegate, uuid);
}

/* This static vfunc can run in GIO worker threads before the sidebar has loaded.
 * Never touch the account monitor's main-context map here. Resolve an immutable
 * mount directly from the authoritative engine and bind it to its unique owner. */
static GMount *native_mount_path(const gchar *path, GCancellable *cancellable)
{
    GUnixMountEntry *entry = g_unix_mount_entry_at(path, NULL);
    gboolean owned = entry != NULL &&
        g_strcmp0(g_unix_mount_entry_get_device_path(entry), "syncjetty") == 0;
    if (entry != NULL)
        g_unix_mount_entry_free(entry);
    if (!owned) {
        GNativeVolumeMonitorClass *klass = select_delegate();
        return klass != NULL && klass->get_mount_for_mount_path != NULL ?
            klass->get_mount_for_mount_path(path, cancellable) : NULL;
    }
    GDBusConnection *connection = g_bus_get_sync(G_BUS_TYPE_SESSION, cancellable, NULL);
    GMount *result = NULL;
    if (connection == NULL)
        return NULL;
    gchar *bus_name = surface_name();
    GVariant *owner_reply = g_dbus_connection_call_sync(connection,
        "org.freedesktop.DBus", "/org/freedesktop/DBus", "org.freedesktop.DBus",
        "GetNameOwner", g_variant_new("(s)", bus_name), G_VARIANT_TYPE("(s)"),
        G_DBUS_CALL_FLAGS_NO_AUTO_START, 5000, cancellable, NULL);
    g_free(bus_name);
    if (owner_reply != NULL) {
        const gchar *owner;
        g_variant_get(owner_reply, "(&s)", &owner);
        GVariant *reply = g_dbus_connection_call_sync(connection, owner, DRIVE_PATH,
            DRIVE_INTERFACE, "ListMounts", NULL, G_VARIANT_TYPE("(a(sstss))"),
            G_DBUS_CALL_FLAGS_NO_AUTO_START, 5000, cancellable, NULL);
        if (reply != NULL) {
            GVariantIter *records;
            const gchar *id, *email, *uri, *icon;
            guint64 mount_id;
            GFile *wanted = g_file_new_for_path(path);
            g_variant_get(reply, "(a(sstss))", &records);
            while (g_variant_iter_loop(records, "(&s&st&s&s)", &id, &email, &mount_id, &uri, &icon)) {
                GFile *root = g_file_new_for_uri(uri);
                if (mount_id != 0 && g_file_equal(wanted, root)) {
                    SyncjettyMount *mount = g_object_new(syncjetty_mount_get_type(), NULL);
                    mount->account_id = g_strdup(id);
                    mount->mount_id = mount_id;
                    mount->uuid = g_strdup_printf("syncjetty:%s", id);
                    mount->name = g_strdup_printf("Google Drive — %s", email);
                    mount->icon = g_strdup(*icon ? icon : "folder-remote-symbolic");
                    mount->root = g_object_ref(root);
                    mount->connection = g_object_ref(connection);
                    mount->owner = g_strdup(owner);
                    mount->active = TRUE;
                    result = G_MOUNT(mount);
                }
                g_object_unref(root);
                if (result != NULL)
                    break;
            }
            g_variant_iter_free(records);
            g_object_unref(wanted);
            g_variant_unref(reply);
        }
        g_variant_unref(owner_reply);
    }
    g_object_unref(connection);
    /* No native fallback for Syncjetty even on missing/failed engine RPC. */
    return result;
}

static void syncjetty_native_dispose(GObject *object)
{
    SyncjettyNative *self = (SyncjettyNative *)object;
    if (self->accounts != NULL)
        g_signal_handlers_disconnect_by_data(self->accounts, self);
    if (self->delegate != NULL)
        g_signal_handlers_disconnect_by_data(self->delegate, self);
    g_clear_object(&self->accounts);
    g_clear_object(&self->delegate);
    g_clear_pointer(&self->owned_native, g_hash_table_unref);
    G_OBJECT_CLASS(syncjetty_native_parent_class)->dispose(object);
}

static void syncjetty_native_class_init(SyncjettyNativeClass *klass)
{
    GVolumeMonitorClass *volume = G_VOLUME_MONITOR_CLASS(klass);
    G_OBJECT_CLASS(klass)->dispose = syncjetty_native_dispose;
    volume->is_supported = native_supported;
    volume->get_mounts = native_mounts;
    volume->get_volumes = native_volumes;
    volume->get_connected_drives = native_drives;
    volume->get_mount_for_uuid = native_mount_uuid;
    volume->get_volume_for_uuid = native_volume_uuid;
    klass->get_mount_for_mount_path = native_mount_path;
}

static void syncjetty_native_class_finalize(SyncjettyNativeClass *klass)
{
    (void)klass;
}

static void syncjetty_native_init(SyncjettyNative *self)
{
    GNativeVolumeMonitorClass *klass = select_delegate();
    const gchar *mount_signals[] = { "mount-added", "mount-removed", "mount-changed", "mount-pre-unmount" };
    const gchar *volume_signals[] = { "volume-added", "volume-removed", "volume-changed" };
    const gchar *drive_signals[] = { "drive-connected", "drive-disconnected", "drive-changed", "drive-eject-button", "drive-stop-button" };
    self->owned_native = g_hash_table_new_full(g_direct_hash, g_direct_equal, g_object_unref, NULL);
    self->delegate = g_object_new(G_TYPE_FROM_CLASS(klass), NULL);
    /* Seed before any client can enumerate or receive a delegate event. */
    GList *initial = g_volume_monitor_get_mounts(self->delegate);
    for (GList *item = initial; item != NULL; item = item->next)
        native_owned_mount(self, item->data);
    g_list_free_full(initial, g_object_unref);
    self->accounts = g_object_new(syncjetty_monitor_get_type(), NULL);
    for (guint i = 0; i < G_N_ELEMENTS(mount_signals); i++) {
        g_signal_connect(self->delegate, mount_signals[i], G_CALLBACK(forward_mount), self);
        g_signal_connect(self->accounts, mount_signals[i], G_CALLBACK(forward_mount), self);
    }
    for (guint i = 0; i < G_N_ELEMENTS(volume_signals); i++)
        g_signal_connect(self->delegate, volume_signals[i], G_CALLBACK(forward_volume), self);
    for (guint i = 0; i < G_N_ELEMENTS(drive_signals); i++)
        g_signal_connect(self->delegate, drive_signals[i], G_CALLBACK(forward_drive), self);
}

G_MODULE_EXPORT void g_io_module_load(GIOModule *module)
{
    syncjetty_mount_register_type(G_TYPE_MODULE(module));
    syncjetty_monitor_register_type(G_TYPE_MODULE(module));
    syncjetty_native_register_type(G_TYPE_MODULE(module));
    g_io_extension_point_implement(G_NATIVE_VOLUME_MONITOR_EXTENSION_POINT_NAME,
        syncjetty_native_get_type(), "syncjetty", G_MAXINT);
}

G_MODULE_EXPORT gchar **g_io_module_query(void)
{
    const gchar *points[] = { G_NATIVE_VOLUME_MONITOR_EXTENSION_POINT_NAME, NULL };
    return g_strdupv((gchar **)points);
}
