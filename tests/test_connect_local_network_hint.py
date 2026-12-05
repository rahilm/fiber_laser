"""macOS: the first Connect of a new build fails while the Local Network question is open.

Bring-up 2026-12-05: "cannot connect to the motion card at 10.1.1.168:502 (no reply (code
10065))", and the second Connect, after "Allow", worked.  The message now says so on macOS, and
only when the send itself was refused (not for a card that does not answer)."""
from __future__ import annotations

import errno

from mlaser.controller.client import ControllerError
from mlaser.controller.parts.connection import local_network_hint
from mlaser.protocol import frames as F


def test_hint_only_on_macos_and_only_for_a_refused_send():
    refused = ControllerError("no reply", F.ERR_HOST_UNREACHABLE)
    assert "Local Network" in local_network_hint(refused, "darwin")
    assert "Local Network" in local_network_hint(OSError(errno.EHOSTUNREACH, "No route to host"), "darwin")
    assert local_network_hint(ControllerError("no reply", F.ERR_TIMEOUT), "darwin") == ""   # a silent card
    assert local_network_hint(refused, "win32") == "" and local_network_hint(refused, "linux") == ""
