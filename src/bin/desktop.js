// Local macOS accessibility client, run by osascript -l JavaScript.
// Resolve the native executable before asking System Events for any windows.
function faderbirdWindows(exe) {
    const apps = $.NSWorkspace.sharedWorkspace.runningApplications;
    const events = Application("System Events");
    const path = ObjC.unwrap($(exe).stringByResolvingSymlinksInPath);
    const matches = [];
    for (let i = 0; i < apps.count; i++) {
        const app = apps.objectAtIndex(i);
        const url = app.executableURL;
        if (!url || url.isNil() || ObjC.unwrap(url.path.stringByResolvingSymlinksInPath) !== path) continue;
        const pid = app.processIdentifier;
        for (const process of events.processes.whose({unixId: pid})()) {
            if (process.unixId() !== pid) continue;
            for (const root of process.windows()) {
                if (root.name() === "Faderbird") matches.push({pid, process, root});
            }
        }
    }
    return matches;
}

function control(node, path) {
    const attributes = node.attributes.name();
    const read = key => attributes.includes(key) ? node.attributes.byName(key).value() : null;
    const role = read("AXRole");
    if (!role || role === "AXSecureTextField" || read("AXSubrole") === "AXSecureTextField"
            || read("AXProtectedContent")) return null;
    const id = read("AXIdentifier") || "";
    const name = read("AXTitle") || read("AXDescription") || "";
    // System Events exposes positional references. Bind a temporary selector
    // to its process, role and label too, and recheck before acting.
    const keys = {id, name, node: path + ":" + role + ":" + name};
    return {node, path, keys, role, read, attributes};
}

function describe(item) {
    const {node, keys, role, read} = item;
    const patterns = node.actions.name().slice();
    const enabled = read("AXEnabled");
    const selector = keys.id && !/^(name|node):/.test(keys.id) ? keys.id : "node:" + keys.node;
    const row = {selector, id: keys.id, name: keys.name,
        type: role, enabled: enabled === true || enabled === 1, patterns};
    if (role === "AXCheckBox" || role === "AXSwitch") {
        const value = read("AXValue");
        row.toggle = value === 1 || value === true ? "On" :
            value === 0 || value === false ? "Off" : "Indeterminate";
    }
    if (role === "AXSlider" || role === "AXIncrementor") {
        const value = read("AXValue");
        if (Number.isFinite(value)) row.value = value;
    }
    const selected = role === "AXRadioButton" ? read("AXValue") : read("AXSelected");
    if (selected != null) row.selected = selected === true || selected === 1;
    for (const key of ["AXFocused", "AXValue"]) {
        if (item.attributes.includes(key) && node.attributes.byName(key).settable()) patterns.push(key);
    }
    return row;
}

function perform(item, request) {
    const row = describe(item);
    if (!row.enabled) throw new Error("Control unavailable.");
    function action(name) {
        if (row.patterns.filter(p => p === name).length !== 1) {
            throw new Error("Expected one " + name + " action on this control.");
        }
        item.node.actions.byName(name).perform();
    }
    if (request.op === "press") return action("AXPress");
    if (request.op === "scroll") return action("AXScrollToVisible");
    if (request.op === "focus" && row.patterns.includes("AXFocused")) {
        item.node.attributes.byName("AXFocused").value = true;
        return;
    }
    if (request.op === "set") {
        let value = request.value;
        if (row.toggle) {
            value = value.toLowerCase();
            if (!["on", "off"].includes(value) || row.toggle === "Indeterminate") {
                throw new Error("Expected on or off and an unambiguous switch state.");
            }
            if (row.toggle.toLowerCase() !== value) action("AXPress");
            return;
        }
        if (!row.patterns.includes("AXValue")) throw new Error("Control is read-only.");
        if (row.type === "AXSlider" || row.type === "AXIncrementor") {
            const min = item.read("AXMinValue"), max = item.read("AXMaxValue");
            value = value.trim() ? Number(value) : NaN;
            if (![min, max, value].every(Number.isFinite) || value < min || value > max) {
                throw new Error("Value outside slider range.");
            }
        } else if (!["AXTextField", "AXTextArea", "AXComboBox"].includes(row.type)) {
            throw new Error("Expected an editable text field, slider or switch.");
        }
        item.node.attributes.byName("AXValue").value = value;
        return;
    }
    throw new Error("Control does not support this action.");
}

function desktop(request, windows) {
    if (windows.length !== 1) {
        throw new Error("Open one matching Faderbird window and check Accessibility and Automation permissions.");
    }
    const {pid, process, root} = windows[0];
    const matches = [];
    function walk(parent, path) {
        parent.uiElements().forEach((node, index) => {
            const item = control(node, path + "." + index);
            if (!item) return; // Never descend into a secure field.
            if (request.op === "list") matches.push(describe(item));
            else if (item.keys[request.by] === request.key) matches.push(item);
            walk(node, item.path);
        });
    }
    walk(root, String(pid));
    if (request.op === "list") return matches;
    if (matches.length !== 1) throw new Error("Expected one matching control. Run faderbird ui list.");
    const match = matches[0];
    const current = control(match.node, match.path);
    if (!current || process.unixId() !== pid || root.name() !== "Faderbird"
            || current.keys.id !== match.keys.id || current.keys.node !== match.keys.node) {
        throw new Error("Control changed. Run faderbird ui list.");
    }
    perform(current, request);
    return {dispatched: true};
}

function run() {
    ObjC.import("AppKit");
    const data = $.NSFileHandle.fileHandleWithStandardInput.readDataToEndOfFile;
    const request = JSON.parse(ObjC.unwrap($.NSString.alloc.initWithDataEncoding(data, $.NSUTF8StringEncoding)));
    try {
        return JSON.stringify(desktop(request, faderbirdWindows(request.exe)));
    } catch (error) {
        if (error.errorNumber == null) throw error;
        throw new Error("Check Privacy & Security permissions for Accessibility and Automation → System Events. " + error);
    }
}
