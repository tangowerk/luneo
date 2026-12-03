import QtQuick
import Quickshell
import qs.Commons

// luneo: lock redirect. Same IPC target and methods as omarchy.lock, so
// omarchy-system-lock and the Omarchy menu lock through luneo-lock instead.
Item {
  id: root

  property var shell: null

  ShellIpc {
    target: "lock"

    function lock(): string {
      Quickshell.execDetached(["luneo", "lock"])
      return "ok"
    }

    // luneo owns the lock state; Omarchy's sleep-lock path is off while luneo runs.
    function isLocked(): string { return "false" }
    function status(): string { return JSON.stringify({ locked: false, by: "luneo" }) }
    function ping(): string { return "ok" }
  }
}
