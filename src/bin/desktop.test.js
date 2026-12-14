// Executed inside the offline fixture function, with no real Apple events.
function check(condition) {
    if (!condition) throw new Error("System Events fixture assertion failed");
}
function element(attributes, actions = [], children = []) {
    const values = Object.assign({AXRole: "AXButton", AXEnabled: true}, attributes);
    return {
        values,
        uiElements: () => children,
        attributes: {
            name: () => Object.keys(values),
            byName: key => ({
                get value() { return () => values[key]; },
                set value(newValue) { values[key] = newValue; },
                settable: () => ["AXValue", "AXFocused"].includes(key)
            })
        },
        actions: {
            name: () => actions.slice(),
            byName: key => ({perform: () => called.push(key)})
        }
    };
}
const called = [];
const toggle = element({AXRole: "AXCheckBox", AXIdentifier: "check", AXValue: 1}, ["AXPress"]);
const slider = element({AXRole: "AXSlider", AXIdentifier: "gain", AXValue: 1, AXMinValue: -8, AXMaxValue: 8});
const field = element({AXRole: "AXTextField", AXTitle: "Edit", AXValue: "", AXFocused: false}, ["AXScrollToVisible"]);
const secure = element({AXSubrole: "AXSecureTextField"}, [], [element({AXTitle: "Private"})]);
const root = element({}, [], [
    toggle, slider, field, secure,
    element({AXTitle: "Duplicate", AXIdentifier: "name:Edit"}, ["AXPress"]),
    element({AXTitle: "Duplicate", AXIdentifier: "disabled", AXEnabled: false}, ["AXPress"])
]);
root.name = () => "Faderbird";
const $ = path => ({stringByResolvingSymlinksInPath: path});
const ObjC = {unwrap: x => x};
$.NSWorkspace = {sharedWorkspace: {runningApplications: {
    count: 2, objectAtIndex: i => ({processIdentifier: i + 1,
        executableURL: {isNil: () => false, path: $(i ? "/app/faderbird" : "/other/faderbird")}})
}}};
function Application(name) {
    check(name === "System Events");
    return {processes: {whose: query => () => {
        check(query.unixId === 2);
        return [{unixId: () => 2, windows: () => [root, {name: () => "Other"}]}];
    }}};
}
const windows = faderbirdWindows("/app/faderbird");
const invoke = (op, key, value, by = "id") => desktop({op, key, value, by}, windows);
function rejects(...args) {
    try { invoke(...args); } catch (error) { return; }
    throw new Error("Unexpected action " + args);
}
const rows = invoke("list");
check(rows.length === 5 && rows[0].toggle === "On" && rows[1].value === 1);
check(rows[3].selector.startsWith("node:"));
rejects("press", "Private", null, "name");
rejects("press", "Duplicate", null, "name");
rejects("press", "disabled");
rejects("set", "gain", "9");
rejects("set", "gain", "NaN");
invoke("set", "gain", "-3.5");
invoke("set", "check", "on");
invoke("set", "check", "off");
const text = "--json ' $(literal)";
invoke("set", "Edit", text, "name");
invoke("focus", rows[2].selector.slice(5), null, "node");
invoke("scroll", "Edit", null, "name");
check(field.values.AXValue === text && field.values.AXFocused && slider.values.AXValue === -3.5);
check(called.join(",") === "AXPress,AXScrollToVisible");
