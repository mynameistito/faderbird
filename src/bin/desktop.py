"""Local Linux accessibility client. The CLI sends one JSON request on stdin."""
import json
import math
import os
import sys
import time


class TreeChanged(RuntimeError):
    """The accessibility bridge retired an object during traversal."""


def children(parent):
    for index in range(parent.get_child_count()):
        child = parent.get_child_at_index(index)
        if child is None:
            raise TreeChanged("The accessibility tree changed. Run faderbird ui list again.")
        yield child


def window(exe):
    desktop = Atspi.get_desktop(0)
    if desktop is None:
        raise RuntimeError("AT-SPI desktop unavailable. Enable accessibility in your desktop session.")
    matches = []
    for app in children(desktop):
        # libatspi obtains the PID from the accessibility bus, not the app's name.
        try:
            pid = app.get_process_id()
            if not os.path.samefile(f"/proc/{pid}/exe", exe):
                continue
        except (OSError, GLib.Error):
            continue
        for root in children(app):
            if (root.get_process_id() == pid and root.get_name() == "Faderbird"
                    and root.get_role() in (Atspi.Role.FRAME, Atspi.Role.WINDOW)):
                matches.append((pid, root))
    if len(matches) != 1:
        raise RuntimeError("Open one matching Faderbird window and enable AT-SPI in this desktop session.")
    return matches[0]


def controls(pid, parent):
    for node in children(parent):
        if node.get_process_id() != pid or node.get_role() == Atspi.Role.PASSWORD_TEXT:
            continue  # Skip the entire subtree before requesting any names or values.
        ident = node.get_accessible_id() or ""
        name = node.get_name() or ""
        runtime = f"{pid}.{node.path}"
        yield node, {"id": ident, "name": name, "node": runtime}
        yield from controls(pid, node)


def describe(node, keys):
    states = node.get_state_set().contains
    state = Atspi.StateType
    enabled = states(state.ENABLED) and states(state.SENSITIVE) and not states(state.DEFUNCT)
    interfaces = {i.rsplit(".", 1)[-1] for i in node.get_interfaces()}
    patterns = []
    ident = keys["id"]
    selector = ident if ident and not ident.startswith(("name:", "node:")) else "node:" + keys["node"]
    row = dict(selector=selector, id=ident,
               name=keys["name"], type=node.get_role_name(), enabled=enabled, patterns=patterns)
    if "Action" in interfaces:
        patterns.append("Action")
    if "Component" in interfaces:
        patterns.append("ScrollItem")
        if states(state.FOCUSABLE):
            patterns.append("Focus")
    # AccessKit exposes a switch as a toggle button with PRESSED, not CHECKED.
    toggles = (Atspi.Role.TOGGLE_BUTTON, Atspi.Role.CHECK_BOX, getattr(Atspi.Role, "SWITCH", None))
    if node.get_role() in toggles or states(state.CHECKABLE):
        row["toggle"] = ("Indeterminate" if states(state.INDETERMINATE) else
                         "On" if states(state.CHECKED) or states(state.PRESSED) else "Off")
    if states(state.SELECTABLE) or states(state.SELECTED):
        row["selected"] = states(state.SELECTED)
    if "Value" in interfaces:
        patterns.append("RangeValue")
        value = node.get_current_value()
        if math.isfinite(value):
            row["value"] = value
    if "EditableText" in interfaces and states(state.EDITABLE):
        patterns.append("EditableText")
    return row


def press(node):
    actions = [i for i in range(node.get_n_actions())
               if node.get_action_name(i) in ("click", "press", "activate", "toggle")]
    if len(actions) != 1:
        raise RuntimeError("Expected one press action on this control.")
    return node.do_action(actions[0])


def perform(node, row, request):
    if not row["enabled"]:
        raise RuntimeError("Control unavailable.")
    op = request["op"]
    patterns = row["patterns"]
    if op == "press" and "Action" in patterns:
        return press(node)
    if op == "focus" and "Focus" in patterns:
        return node.grab_focus()
    if op == "scroll" and "ScrollItem" in patterns:
        return node.scroll_to(Atspi.ScrollType.ANYWHERE)
    if op == "set":
        if node.get_state_set().contains(Atspi.StateType.READ_ONLY):
            raise RuntimeError("Control is read-only.")
        value = request["value"]
        if "toggle" in row:
            if value.lower() not in ("on", "off") or row["toggle"] == "Indeterminate":
                raise RuntimeError("Expected on or off and an unambiguous switch state.")
            return row["toggle"].lower() == value.lower() or ("Action" in patterns and press(node))
        if "RangeValue" in patterns:
            try:
                number = float(value)
            except ValueError:
                raise RuntimeError("Expected a slider number.") from None
            if not math.isfinite(number) or not node.get_minimum_value() <= number <= node.get_maximum_value():
                raise RuntimeError("Value outside slider range.")
            return node.set_current_value(number)
        if "EditableText" in patterns:
            return node.set_text_contents(value)
    raise RuntimeError("Control does not support this action.")


def read_view(request, pid, root):
    nodes = controls(pid, root)
    if request["op"] == "list":
        return [describe(node, keys) for node, keys in nodes]
    matches = [(node, keys) for node, keys in nodes if keys[request["by"]] == request["key"]]
    if not matches:
        raise TreeChanged("No matching control. Run faderbird ui list.")
    if len(matches) != 1:
        raise RuntimeError("Expected one matching control. Run faderbird ui list.")
    node, keys = matches[0]
    if node.get_process_id() != pid or node.get_role() == Atspi.Role.PASSWORD_TEXT:
        raise RuntimeError("Control changed. Run faderbird ui list.")
    return node, describe(node, keys)


def desktop(request):
    pid, root = window(request["exe"])
    # During a screen change AT-SPI can return a retired child or a stale
    # object path. Retry only reads, on the same window, with a stable selector.
    retryable = request["op"] == "list" or request["by"] == "id"
    for attempt in range(3):
        try:
            result = read_view(request, pid, root)
            break
        except (TreeChanged, GLib.Error):
            if not retryable or attempt == 2:
                raise
            time.sleep(0.1 * (attempt + 1))
            current_pid, current = window(request["exe"])
            if current_pid != pid or current.path != root.path:
                raise RuntimeError("Faderbird window changed. Run faderbird ui list.") from None
            root = current
            root.clear_cache()
    if request["op"] == "list":
        return result
    # Never retry a dispatch. An error may arrive after the app handled it.
    node, row = result
    if not perform(node, row, request):
        raise RuntimeError("AT-SPI rejected the action.")
    return {"dispatched": True}


if __name__ == "__main__":
    try:
        import gi
        gi.require_version("Atspi", "2.0")
        from gi.repository import Atspi, GLib
    except (ImportError, ValueError):
        sys.exit("Faderbird UI needs AT-SPI. Install python3-gi, gir1.2-atspi-2.0 and at-spi2-core.")
    try:
        # Calling get_desktop without a bus can abort inside libatspi.
        if Atspi.init() not in (0, 1):
            sys.exit("Cannot connect to AT-SPI. Enable accessibility and run in your desktop session.")
        print(json.dumps(desktop(json.load(sys.stdin)), allow_nan=False))
    except RuntimeError as error:
        sys.exit(str(error))
    except (GLib.Error, AttributeError, OSError) as error:
        sys.exit(f"Check AT-SPI access in your desktop session and refresh faderbird ui list. {error}")
