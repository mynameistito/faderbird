//! Windows desktop preferences are per user and independent of mix profiles.
use super::*;

pub(super) const TAB: usize = 10;

fn preference(
    name: &'static str,
    hint: &str,
    pref: &crate::desktop::Preference,
    key: &str,
    action: fn(&mut State),
) -> El {
    let mut description = col()
        .grow(1.)
        .gap(5.)
        .child(body(name))
        .child(fine(hint).wrap());
    if !pref.error.is_empty() {
        description = description.child(label(&pref.error, 13., 550., RED).wrap());
    }
    bar()
        .gap(20.)
        .child(description)
        .child(toggle(name, pref.enabled, action).key(key))
}

pub(super) fn view(s: &State) -> El {
    let desktop = &s.desktop;
    let mut content = scroll("desktopPreferences").gap(18.)
        .child(title("Startup and background"))
        .child(line())
        .child(preference("Start Faderbird when I sign in",
            "Reopen Faderbird at Windows sign-in. An active mix resumes on launch. Choose Stop mix before quitting to stay in standby.",
            &desktop.login, "startAtLogin", |s| s.desktop.toggle_login()))
        .child(line())
        .child(preference("Start minimized at sign-in",
            "When Windows starts Faderbird, keep it in the system tray. Open it from the icon near the clock.",
            &desktop.minimized, "startMinimized", |s| s.desktop.minimized.toggle()))
        .child(line())
        .child(preference("Close to system tray",
            "Keep the mix running when you close the window. Select the Faderbird icon near the clock to reopen it.",
            &desktop.close_to_tray, "closeToTray", |s| s.desktop.toggle_close()))
        .child(line())
        .child(bar().child(col().grow(1.).gap(5.)
            .child(body("Quit Faderbird"))
            .child(fine("Stop audio and exit completely. You can also right-click the tray icon and choose Quit.").wrap()))
            .child(button_base("Quit Faderbird", false).key("quitDesktop")
                .on_press(|_: &mut State, tx: &mut rune::Tx| tx.quit())));
    if desktop.tray.as_ref().is_some_and(|tray| !tray.available()) {
        content = content.child(
            fine("The tray icon is unavailable. Closing the window will quit Faderbird.").wrap(),
        );
    }
    if !desktop.tray_error.is_empty() {
        content = content.child(label(&desktop.tray_error, 13., 550., RED).wrap());
    }
    panel().grow(1.).child(content)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn general_preferences_are_separate_from_the_mix() {
        let s = State::test_state();
        let session = s.session.clone();
        let mut rt = rune::Runtime::new(
            s,
            super::super::view,
            (1070., 650.),
            rune::Env::new(true, 1.),
        );
        rt.click("nav1");
        rt.click("nav10");
        assert_eq!(rt.state.tab, TAB);
        assert!(rt.find("quitDesktop").is_some());
        assert!(!rt.state.desktop.login.enabled);
        assert!(rt.state.desktop.close_to_tray.enabled);
        assert!(!rt.state.desktop.minimized.enabled);
        rt.click("startMinimized");
        rt.click("startAtLogin");
        rt.click("closeToTray");
        rt.click("nav0");
        rt.click("nav1");
        rt.click("nav10");
        assert!(rt.state.desktop.minimized.enabled);
        assert!(rt.state.desktop.login.enabled);
        assert!(!rt.state.desktop.close_to_tray.enabled);
        assert!(!rt.state.start_when_ready);
        assert!(rt.state.engine.is_none());
        assert!(rt.state.session == session);
        assert!(rt.state.save.is_none());
    }
}
