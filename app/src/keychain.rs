//! The macOS Keychain: which item Chromium keeps the key it encrypts cookies
//! and saved passwords with in, and reading another browser's key when the
//! person imports from it.
//!
//! Left alone, Chromium keeps the key in an item called "Chromium Safe
//! Storage", the same for every unbranded Chromium on the Mac, and macOS asks
//! on first launch whether one may read another's secret. So the engine is
//! told to use an item of Sedna's own ([`item`]), which Sedna makes itself and
//! is never asked about.

/// Sedna's own item. Changing either name signs everyone out: the key stays
/// behind under the old one.
const SERVICE: &str = "Sedna Safe Storage";
const ACCOUNT: &str = "Sedna";

/// Why reading another browser's Safe Storage item from macOS Keychain failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeychainError {
    /// The user clicked Deny or Cancel on the macOS Keychain prompt.
    UserDenied,
    /// Any other Security.framework `OSStatus` error code.
    OsStatus(i32),
}

/// Reads another browser's Safe Storage password from the login Keychain.
/// Never call during scanning — only when the user explicitly imports cookies.
pub(crate) fn read_browser_secret(
    service: &str,
    account: &str,
) -> Result<Option<Vec<u8>>, KeychainError> {
    const ERR_SEC_USER_CANCELED: i32 = -128;
    const ERR_SEC_AUTH_FAILED: i32 = -25293;

    store::read(service, account).map_err(|status| match status {
        ERR_SEC_USER_CANCELED | ERR_SEC_AUTH_FAILED => KeychainError::UserDenied,
        other => KeychainError::OsStatus(other),
    })
}

/// The item the engine is to keep its key in, as service and account names.
pub fn item() -> (String, String) {
    (SERVICE.to_string(), ACCOUNT.to_string())
}

#[cfg(target_os = "macos")]
mod store {
    //! Generic passwords in the user's login keychain, which is where
    //! Chromium keeps its own.

    use std::ffi::{c_char, c_void};

    /// `errSecItemNotFound`.
    const NOT_FOUND: i32 = -25300;

    #[link(name = "Security", kind = "framework")]
    extern "C" {
        fn SecKeychainFindGenericPassword(
            keychain: *const c_void,
            service_length: u32,
            service: *const c_char,
            account_length: u32,
            account: *const c_char,
            password_length: *mut u32,
            password: *mut *mut c_void,
            item: *mut *const c_void,
        ) -> i32;
        fn SecKeychainItemFreeContent(attributes: *const c_void, data: *mut c_void) -> i32;
    }

    /// The secret of an item, or `None` if there is no such item.
    pub fn read(service: &str, account: &str) -> Result<Option<Vec<u8>>, i32> {
        let mut length = 0u32;
        let mut data: *mut c_void = std::ptr::null_mut();
        // SAFETY: the strings are passed with their lengths, the keychain
        // may be null for the default search list, and what comes back in
        // `data` is `length` bytes that are copied and then freed the way the
        // call asks.
        unsafe {
            let status = SecKeychainFindGenericPassword(
                std::ptr::null(),
                service.len() as u32,
                service.as_ptr().cast(),
                account.len() as u32,
                account.as_ptr().cast(),
                &mut length,
                &mut data,
                std::ptr::null_mut(),
            );
            match status {
                0 if !data.is_null() => {
                    let secret =
                        std::slice::from_raw_parts(data.cast::<u8>(), length as usize).to_vec();
                    SecKeychainItemFreeContent(std::ptr::null(), data);
                    Ok(Some(secret))
                }
                0 | NOT_FOUND => Ok(None),
                other => Err(other),
            }
        }
    }
}

#[cfg(not(target_os = "macos"))]
mod store {
    pub fn read(_service: &str, _account: &str) -> Result<Option<Vec<u8>>, i32> {
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_item_is_not_the_one_every_chromium_shares() {
        assert_eq!(
            item(),
            ("Sedna Safe Storage".to_string(), "Sedna".to_string())
        );
        assert_ne!(SERVICE, "Chromium Safe Storage");
    }
}
