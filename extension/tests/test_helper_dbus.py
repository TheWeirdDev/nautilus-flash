"""Integration: helper.activate against a real GApplication on a private bus.

Uses Gio.TestDBus (isolated dbus-daemon), so nothing touches the session bus.
"""

from __future__ import annotations

import pytest

gi = pytest.importorskip("gi")
from gi.repository import Gio, GLib  # noqa: E402

from nautilus_flash_ext import contract, helper  # noqa: E402
from nautilus_flash_ext.decide import Operation  # noqa: E402

TIMEOUT_MS = 5_000


@pytest.fixture
def bus():
    if not GLib.find_program_in_path("dbus-daemon"):
        pytest.skip("dbus-daemon not installed")
    tdb = Gio.TestDBus.new(Gio.TestDBusFlags.NONE)
    tdb.up()
    address = tdb.get_bus_address()
    assert address is not None
    conn = Gio.DBusConnection.new_for_address_sync(
        address,
        Gio.DBusConnectionFlags.AUTHENTICATION_CLIENT
        | Gio.DBusConnectionFlags.MESSAGE_BUS_CONNECTION,
        None,
        None,
    )
    yield conn
    conn.close_sync(None)
    tdb.down()


def _spin(ctx: GLib.MainContext, done: list) -> None:
    deadline = GLib.get_monotonic_time() + TIMEOUT_MS * 1000
    while not done and GLib.get_monotonic_time() < deadline:
        ctx.iteration(True)
    assert done, "timed out"


def _fake_app(conn: Gio.DBusConnection, received: list) -> Gio.Application:
    """Stand-in for nautilus-flash exporting the same actions."""
    app = Gio.Application(application_id=contract.APP_ID)
    group = Gio.SimpleActionGroup()
    for name in ("copy", "move"):
        action = Gio.SimpleAction.new(
            name, GLib.VariantType(contract.ACTION_PARAM_TYPE)
        )
        action.connect(
            "activate", lambda a, p: received.append((a.get_name(), p.unpack()))
        )
        app.add_action(action)
        group.add_action(action)
    conn.export_action_group(contract.OBJECT_PATH, group)
    own = Gio.bus_own_name_on_connection(
        conn, contract.APP_ID, Gio.BusNameOwnerFlags.NONE, None, None
    )
    assert own
    return app


def test_activate_delivers_copy_and_move(bus):
    ctx = GLib.MainContext.default()
    received: list = []
    _fake_app(bus, received)

    for op, uris in (
        (Operation.COPY, ["file:///src/a", "file:///src/b%20c"]),
        (Operation.MOVE, ["file:///src/d"]),
    ):
        done: list = []
        helper.activate(
            bus,
            op,
            "file:///dst",
            uris,
            activation_token="tok-123",
            on_done=done.append,
        )
        _spin(ctx, done)
        assert done == [None]

    while len(received) < 2:
        ctx.iteration(True)
    assert received == [
        ("copy", ("file:///dst", ["file:///src/a", "file:///src/b%20c"])),
        ("move", ("file:///dst", ["file:///src/d"])),
    ]


def test_activate_reports_missing_app(bus):
    ctx = GLib.MainContext.default()
    done: list = []
    helper.activate(
        bus,
        Operation.COPY,
        "file:///d",
        ["file:///a"],
        activation_token=None,
        on_done=done.append,
    )
    _spin(ctx, done)
    assert isinstance(done[0], GLib.Error)
    # No app on the bus: provably not delivered, so stock paste may run.
    assert helper.delivery(done[0]) is helper.Delivery.NOT_DELIVERED


def _err(quark: int, code: int) -> GLib.Error:
    return GLib.Error.new_literal(quark, "boom", code)


@pytest.mark.parametrize(
    ("err", "expected"),
    [
        (None, helper.Delivery.ACCEPTED),
        (
            _err(Gio.DBusError.quark(), Gio.DBusError.SERVICE_UNKNOWN),
            helper.Delivery.NOT_DELIVERED,
        ),
        (
            _err(Gio.DBusError.quark(), Gio.DBusError.NAME_HAS_NO_OWNER),
            helper.Delivery.NOT_DELIVERED,
        ),
        (
            _err(Gio.DBusError.quark(), Gio.DBusError.SPAWN_CHILD_EXITED),
            helper.Delivery.NOT_DELIVERED,
        ),
        # The app may have accepted it: falling back could paste twice.
        (
            _err(Gio.io_error_quark(), Gio.IOErrorEnum.TIMED_OUT),
            helper.Delivery.UNKNOWN,
        ),
        (_err(Gio.DBusError.quark(), Gio.DBusError.NO_REPLY), helper.Delivery.UNKNOWN),
        (_err(Gio.DBusError.quark(), Gio.DBusError.TIMEOUT), helper.Delivery.UNKNOWN),
        (
            _err(Gio.DBusError.quark(), Gio.DBusError.DISCONNECTED),
            helper.Delivery.UNKNOWN,
        ),
        (_err(Gio.io_error_quark(), Gio.IOErrorEnum.CLOSED), helper.Delivery.UNKNOWN),
    ],
)
def test_delivery_falls_back_only_when_provably_undelivered(err, expected):
    assert helper.delivery(err) is expected


def test_platform_data_carries_activation_token():
    v = helper.activate_params(Operation.MOVE, "file:///d", ["file:///a"], "tok")
    assert v.get_type_string() == "(sava{sv})"
    action, params, platform = v.unpack()
    assert action == "move"
    assert params == [("file:///d", ["file:///a"])]
    assert platform == {"activation-token": "tok", "desktop-startup-id": "tok"}
    _, _, empty = helper.activate_params(Operation.COPY, "file:///d", [], None).unpack()
    assert empty == {}
