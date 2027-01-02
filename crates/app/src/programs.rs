// SPDX-License-Identifier: GPL-3.0-or-later

//! What the programs this app starts are not given: what it told the Vulkan loader for itself
//! (D221).
//!
//! Where `main` set `VK_LOADER_DRIVERS_DISABLE`, a program started as this process's child
//! would inherit it, and an image viewer would run without drivers it may want. Little of
//! what the app opens is started that way. A link, a folder and a file shown in its folder
//! go to the desktop portal, which GTK's launchers call whenever there is one, natively too,
//! and the portal starts the program. A program that is started over D-Bus is the bus's. What
//! is left is GIO's own start of the default application for a file, which a card's Preview
//! makes, and it is given [`context`].

use std::cell::Cell;

use gtk::gio;
use gtk::prelude::*;

thread_local! {
    /// The variable is this app's doing, and not the environment it was started with.
    static SET_HERE: Cell<bool> = const { Cell::new(false) };
}

/// `main` set the variable.
pub fn drivers_were_skipped() {
    SET_HERE.set(true);
}

/// The context for a start through GIO that needs none otherwise: there is still none where
/// there is nothing to take away.
pub fn context() -> Option<gio::AppLaunchContext> {
    SET_HERE.get().then(|| without_the_variable(gio::AppLaunchContext::new()))
}

fn without_the_variable(context: gio::AppLaunchContext) -> gio::AppLaunchContext {
    context.unsetenv(octosnap_sys::DISABLE_DRIVERS);
    context
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_program_started_with_the_context_does_not_get_the_variable() {
        let name = octosnap_sys::DISABLE_DRIVERS;
        let context = gio::AppLaunchContext::new();
        context.setenv(name, "*lvp*");
        let has = |context: &gio::AppLaunchContext| {
            let set = format!("{name}=");
            context.environment().iter().any(|line| line.to_string_lossy().starts_with(&set))
        };
        assert!(has(&context));
        assert!(!has(&without_the_variable(context)));
    }
}
