// "target" is null for enumeration. Only the activation request can change focus.
(function () {
    function reply(result) {
        callDBus(destination, "/SkyPath", "org.skypath.Windows", "Result", JSON.stringify(result));
    }
    try {
        const windows = workspace.windowList();
        if (target !== null) {
            for (const w of windows) {
                if (String(w.internalId) === target) {
                    if (w.minimized) w.minimized = false;
                    // Re-assigning the already-active window is a no-op in KWin, which leaves
                    // wl_keyboard unfocused after a layer-shell surface drops keyboard mode.
                    if (workspace.activeWindow === w) workspace.activeWindow = null;
                    workspace.activeWindow = w;
                    reply(true);
                    return;
                }
            }
            reply(false);
            return;
        }
        const result = [];
        for (const w of windows) {
            if (w.deleted || w.popupWindow || (!w.normalWindow && !w.dialog && !w.utility)) continue;
            const g = w.frameGeometry;
            const desktop = (typeof workspace.currentDesktopForScreen === "function" && w.output
                && workspace.currentDesktopForScreen(w.output)) || workspace.currentDesktop;
            const visible = (!w.desktops.length || w.desktops.indexOf(desktop) >= 0)
                && (!w.activities.length || w.activities.indexOf(workspace.currentActivity) >= 0);
            result.push({
                native: String(w.internalId),
                appId: String(w.desktopFileName || w.resourceName || ""),
                wmClass: String(w.resourceClass || ""),
                title: String(w.caption || ""),
                pid: w.pid > 0 ? w.pid : null,
                bounds: visible ? {x: Math.round(g.x), y: Math.round(g.y),
                    width: Math.round(g.width), height: Math.round(g.height)} : null,
                focused: w === workspace.activeWindow,
                minimized: w.minimized,
                order: w.stackingOrder
            });
        }
        reply(result.sort((a, b) => b.order - a.order));
    } catch (error) {
        reply({error: String(error)});
    }
})();
