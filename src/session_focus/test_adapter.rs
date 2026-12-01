use std::cell::RefCell;

use super::{FocusAdapter, FocusError, PlatformRegistration};

pub(super) struct Adapter;

const READY: &str = "test-window";
const FAILURE: &str = "unconfirmed-test-window";

thread_local! {
    static BEFORE_FOCUS: RefCell<Option<Box<dyn FnOnce()>>> = RefCell::new(None);
}

impl FocusAdapter for Adapter {
    fn registration_version(&self) -> u16 {
        u16::MAX
    }

    fn discover(&self) -> Result<String, FocusError> {
        Ok(READY.into())
    }

    fn supports_payload(&self, payload: &str) -> bool {
        matches!(payload, READY | FAILURE)
    }

    fn focus(
        &self,
        payload: &str,
        revalidate: &mut dyn FnMut() -> Result<(), FocusError>,
    ) -> Result<(), FocusError> {
        if !self.supports_payload(payload) {
            return Err(FocusError::Unsupported);
        }
        if let Some(hook) = BEFORE_FOCUS.with(|slot| slot.borrow_mut().take()) {
            hook();
        }
        revalidate()?;
        if payload == FAILURE {
            Err(FocusError::Platform)
        } else {
            Ok(())
        }
    }
}

pub(crate) fn ready_registration() -> PlatformRegistration {
    PlatformRegistration::test_raw(Adapter.registration_version(), Adapter.discover().unwrap())
}

pub(crate) fn failing_registration() -> PlatformRegistration {
    PlatformRegistration::test_raw(Adapter.registration_version(), FAILURE)
}

pub(crate) fn with_before_focus<T>(hook: impl FnOnce() + 'static, run: impl FnOnce() -> T) -> T {
    BEFORE_FOCUS.with(|slot| {
        assert!(slot.borrow_mut().replace(Box::new(hook)).is_none());
    });
    let result = run();
    assert!(BEFORE_FOCUS.with(|slot| slot.borrow_mut().take()).is_none());
    result
}
