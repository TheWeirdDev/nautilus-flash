# Phase 0 spike findings — in-process Ctrl+V interception

Target: Nautilus 51.2, nautilus-python 4.2, GTK 4.24.2. Result: **GO** for the interceptor.

## Hard constraint: never serialize a local clipboard

`Gdk.Clipboard.read_async()` on a clipboard owned by Nautilus deadlocks the
process (main thread stuck in `g_cond_wait`):

```
gdk_clipboard_read_async
  -> gdk_clipboard_read_local_async        (creates in-process gdk_pipe_io_stream)
     -> Nautilus content-provider writer   (blocking g_output_stream_printf)
        -> GdkPipeOutputStream write       (rendezvous: waits for a reader)
```

The writer runs *before* the stream is returned to the caller, so no async
wrapper on our side can help. Same class of bug: any synchronous D-Bus call to
`org.freedesktop.FileManager1` from inside Nautilus (Nautilus serves it).

Rules for any code running inside Nautilus:
- Local clipboard: `read_value_async(Gdk.FileList)` only, and only when
  `formats.contain_gtype(GdkFileList)`. GTK calls the provider getter directly
  (`gdk_clipboard_read_value_internal`), no pipe.
- Remote clipboard (`is_local() == False`): `read_async` of
  `x-special/gnome-copied-files` is safe (another process writes the pipe).
- No `*_sync` call that Nautilus' own main loop must answer.
- `Gdk.ContentProvider.get_value()` is unusable from PyGObject (uninitialized
  out GValue -> `G_IS_VALUE` critical).

## Verified mechanisms

| Need | Mechanism | Status |
|---|---|---|
| See Ctrl+V first | capture-phase `Gtk.EventControllerKey` on each `NautilusWindow` (via `Gtk.Window.get_toplevels()`) | ✅ |
| Skip text entries | `window.get_focus()` is `Gtk.Editable`/`Gtk.Text`/`Gtk.TextView` (location bar = `GtkText`, file view = `GtkListItemWidget`) | ✅ |
| Files to paste | local: `read_value_async(GdkFileList)` | ✅ |
| Copy vs cut | observe Ctrl+C/Ctrl+X (not swallowed), bind to the next clipboard `changed` within 1 s; unknown -> fall through | ✅ |
| Target folder | `window.props.active-slot` -> `slot.props.location` (`GFile`), `slot.props.loading` | ✅ exact per tab |

## Rejected

- `OpenWindowsWithLocations` (D-Bus): lists tabs in tab order, not active-first.
- `MenuProvider.get_background_items(current_folder)` as a location cache:
  not refreshed on tab switch before the next key press.

## Paste accelerators and fallback (nautilus-files-view.c, 51.2)

- `view.paste_accel` is bound to `<control>v|<shift>Insert|<shift>KP_Insert`
  -> the interceptor must handle all three.
- The `view` action group is inserted on the window root, so after the key is
  swallowed, an async failure re-dispatches the stock paste with
  `window.activate_action("view.paste_accel", None)`.
- The swallow decision itself uses only synchronous, in-memory checks (focus,
  clipboard formats, tracked mode, active-slot location/loading); the file
  list is then read asynchronously.

## Interceptor fall-through rules (stock Nautilus paste runs)

Text focus · clipboard lacks `GdkFileList` · mode unknown · slot `loading` ·
location has no local path (`trash://`, `recent://`, search, network) ·
helper unavailable · any exception.
