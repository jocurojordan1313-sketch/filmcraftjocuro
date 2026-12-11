//! Bin Goblin: hover text on items of the macOS menu bar. The menu toolkit gives native items no
//! tooltip, so the text is set on the `NSMenuItem` itself; macOS shows it after its own hover delay.
//! A rebuilt menu loses it, so [`apply`] runs again now and then.

/// Sets `tip` on every menu-bar item titled `title` that has no tooltip yet.
#[cfg(target_os = "macos")]
pub fn apply(tips: &[(&str, &str)]) {
    use objc2::MainThreadMarker;
    use objc2_app_kit::NSApplication;
    use objc2_foundation::NSString;
    let Some(mtm) = MainThreadMarker::new() else { return };
    let Some(bar) = NSApplication::sharedApplication(mtm).mainMenu() else { return };
    for top in bar.itemArray().iter() {
        let Some(menu) = top.submenu() else { continue };
        for item in menu.itemArray().iter() {
            let title = item.title().to_string();
            if let Some((_, tip)) = tips.iter().find(|(t, _)| *t == title)
                && item.toolTip().is_none()
            {
                item.setToolTip(Some(&NSString::from_str(tip)));
            }
        }
    }
}

/// Elsewhere the app draws its own menus, which show the rows' tooltips.
#[cfg(not(target_os = "macos"))]
pub fn apply(_tips: &[(&str, &str)]) {}
