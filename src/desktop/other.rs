//! macOS and Linux: nothing works yet, and every call says so.

use std::sync::Arc;

use super::{App, Area, Frame, Guard, Input, Owner, Page, Screen, UNAVAILABLE, Window};

pub struct Native;

impl Screen for Native {
    fn windows(&self) -> Result<Vec<Window>, String> {
        Err(UNAVAILABLE.into())
    }
    fn read(&self, _: isize) -> Result<Page, String> {
        Err(UNAVAILABLE.into())
    }
    fn capture(&self, _: Area) -> Result<Frame, String> {
        Err(UNAVAILABLE.into())
    }
    fn find_app(&self, _: &str) -> Result<App, String> {
        Err(UNAVAILABLE.into())
    }
    fn open(&self, _: &App, _: &Guard) -> Result<(), String> {
        Err(UNAVAILABLE.into())
    }
    fn act(&self, _: &Window, _: &Input, _: &Arc<Guard>) -> Result<(), String> {
        Err(UNAVAILABLE.into())
    }
    fn watch_owner(&self) -> Result<Arc<Owner>, String> {
        Err(UNAVAILABLE.into())
    }
}
