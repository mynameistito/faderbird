"""In-memory AT-SPI objects. No session bus, desktop or gi module required."""
from types import SimpleNamespace as Obj

flags = "ENABLED SENSITIVE DEFUNCT FOCUSABLE CHECKABLE INDETERMINATE CHECKED PRESSED SELECTABLE SELECTED EDITABLE READ_ONLY"
states = Obj(**{name: name for name in flags.split()})
roles = Obj(FRAME="frame", WINDOW="window", PASSWORD_TEXT="password",
            CHECK_BOX="checkbox", TOGGLE_BUTTON="toggle")
events = []


def record(value):
    events.append(value)
    return True


def element(ident, name="", role="button", extra=(), interfaces=("Action",), kids=(), pid=42):
    active = {"ENABLED", "SENSITIVE", *extra}
    return Obj(
        path="/object/" + ident, get_process_id=lambda: pid, get_role=lambda: role,
        get_child_count=lambda: len(kids), get_child_at_index=kids.__getitem__,
        get_role_name=lambda: role, get_accessible_id=lambda: ident, get_name=lambda: name,
        get_state_set=lambda: Obj(contains=active.__contains__), get_interfaces=lambda: interfaces,
        get_n_actions=lambda: 1, get_action_name=lambda i: "click", do_action=lambda i: record(ident),
        get_current_value=lambda: 1.5, get_maximum_value=lambda: 8, get_minimum_value=lambda: -8,
        set_current_value=record, set_text_contents=record, grab_focus=lambda: record("focus"),
        scroll_to=record, states=active)


disabled = element("disabled", "Duplicate")
disabled.states.remove("ENABLED")
root = element("root", "Faderbird", "frame", kids=[
    element("check", role="toggle", extra=["PRESSED"]),
    element("gain", interfaces=["Value"]),
    element("edit", "Edit", extra=["EDITABLE", "FOCUSABLE"], interfaces=["EditableText", "Component"]),
    element("password", role="password", kids=[element("private")]),
    element("name:Edit", "Duplicate"), disabled, element("foreign", pid=7),
])
app = element("app", kids=[root, element("wrong", "Other", "frame")])
bus = element("bus", kids=[app, element("unrelated", kids=[root], pid=7)])
Atspi = Obj(get_desktop=lambda i: bus, Role=roles, StateType=states, ScrollType=Obj(ANYWHERE="scroll"))
GLib = Obj(Error=type("AtspiError", (RuntimeError,), {}))
# Record retry delays without waiting in the fixture.
delays = []
time = Obj(sleep=delays.append)
root.clear_cache = lambda: None
os.path.samefile = lambda path, exe: path == "/proc/42/exe" and exe == "/app/faderbird"


def invoke(op, key="", value=None, by="id"):
    return desktop(dict(op=op, exe="/app/faderbird", key=key, value=value, by=by))


def rejects(*args):
    try:
        invoke(*args)
    except RuntimeError:
        return
    raise AssertionError(args)


rows = invoke("list")
assert len(rows) == 5 and rows[0]["toggle"] == "On" and rows[1]["value"] == 1.5
assert rows[3]["selector"].startswith("node:")
rejects("press", "private")
rejects("press", "foreign")
rejects("press", "disabled")
rejects("press", "Duplicate", None, "name")
rejects("set", "gain", "9")
rejects("set", "gain", "NaN")
root.get_child_at_index(1).states.add("READ_ONLY")
rejects("set", "gain", "2")
root.get_child_at_index(1).states.remove("READ_ONLY")
invoke("set", "gain", "-3.5")
invoke("set", "check", "on")
invoke("set", "check", "off")
text = "--json ' $(literal)"
invoke("set", "Edit", text, "name")
invoke("focus", "42./object/edit", None, "node")
invoke("scroll", "edit")
assert events == [-3.5, "check", text, "focus", "scroll"]

# A view can retire nodes while the tree is being read, but a queued action
# must never run twice if the bridge disconnects after dispatch.
snapshot = root.get_child_at_index
calls = []


original_count = root.get_child_count
delays.clear()
root.get_child_count = lambda: original_count() if delays else 0
assert invoke("focus", "edit") == {"dispatched": True}
assert delays == [0.1] and events.count("focus") == 2
root.get_child_count = original_count


def interrupted(index):
    if index == 1 and not calls:
        calls.append(index)
        raise GLib.Error("Unknown object")
    return snapshot(index)


root.get_child_at_index = interrupted
assert invoke("list") == rows and calls == [1]
calls.clear()


def removed(index):
    if index == 1 and not calls:
        calls.append(index)
        return None
    return snapshot(index)


root.get_child_at_index = removed
assert invoke("press", "check") == {"dispatched": True}
assert events.count("check") == 2 and calls == [1]
calls.clear()
rejects("press", "42./object/check", None, "node")
assert events.count("check") == 2
calls.clear()
rejects("set", "Edit", "replacement", "name")
assert calls == [1] and "replacement" not in events
calls.clear()


def gone(index):
    calls.append(index)
    raise GLib.Error("Unknown object")


root.get_child_at_index = gone
rejects("list")
assert calls == [0, 0, 0]
calls.clear()
other = element("other", "Faderbird", "frame", kids=[snapshot(0)])
original_child = app.get_child_at_index


def replaced(index):
    if index == 0 and calls:
        return other
    return original_child(index)


app.get_child_at_index = replaced
rejects("press", "check")
assert calls == [0] and events.count("check") == 2
app.get_child_at_index = original_child
root.get_child_at_index = snapshot


def dispatched_then_lost(_):
    events.append("sent")
    raise GLib.Error("No response after dispatch")


snapshot(0).do_action = dispatched_then_lost
rejects("press", "check")
assert events.count("sent") == 1
