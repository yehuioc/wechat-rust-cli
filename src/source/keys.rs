//! Protect the user's own assistant session using Windows DPAPI.
use super::error;
use crate::domain::Result;
pub trait KeyProtector {
    fn protect(&mut self, clear: &[u8], context: &[u8]) -> Result<Vec<u8>>;
    fn unprotect(&mut self, protected: &[u8], context: &[u8]) -> Result<Vec<u8>>;
}
pub(crate) struct UserDpapi;
#[cfg(windows)]
impl KeyProtector for UserDpapi {
    fn protect(&mut self, clear: &[u8], context: &[u8]) -> Result<Vec<u8>> {
        native::dpapi(clear, context, false)
    }
    fn unprotect(&mut self, protected: &[u8], context: &[u8]) -> Result<Vec<u8>> {
        native::dpapi(protected, context, true)
    }
}
#[cfg(not(windows))]
impl KeyProtector for UserDpapi {
    fn protect(&mut self, _: &[u8], _: &[u8]) -> Result<Vec<u8>> {
        Err(error(
            "KEY_PLATFORM_UNSUPPORTED",
            "key_file",
            "用户级DPAPI只支持Windows",
            "不会写入明文或替换保护方式",
        ))
    }
    fn unprotect(&mut self, _: &[u8], _: &[u8]) -> Result<Vec<u8>> {
        Err(error(
            "KEY_PLATFORM_UNSUPPORTED",
            "key_file",
            "用户级DPAPI只支持Windows",
            "使用原Windows用户配置；不会回退读取明文",
        ))
    }
}


#[cfg(windows)]
mod native {
    use super::*;
    use crate::domain::Diagnostic;
    use windows::Win32::{
        Foundation::{HLOCAL, LocalFree},
        Security::Cryptography::{CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData, CryptUnprotectData},
    };
    fn win_error(code: &str, stage: &str, e: windows::core::Error) -> Diagnostic {
        error(
            code,
            stage,
            &format!("Windows调用失败：HRESULT={:08x}", e.code().0 as u32),
            "核对当前 Windows 用户及数据保护服务",
        )
    }
    pub(super) fn dpapi(input: &[u8], context: &[u8], unprotect: bool) -> Result<Vec<u8>> {
        let len = u32::try_from(input.len()).map_err(|_| {
            error(
                "KEY_PROTECT_INPUT",
                "key_file",
                "保护数据超出DPAPI长度范围",
                "核对受保护文件格式",
            )
        })?;
        let data = CRYPT_INTEGER_BLOB {
            cbData: len,
            pbData: input.as_ptr() as *mut u8,
        };
        let entropy = CRYPT_INTEGER_BLOB {
            cbData: context.len() as u32,
            pbData: context.as_ptr() as *mut u8,
        };
        let mut output = CRYPT_INTEGER_BLOB::default();
        let call = unsafe {
            if unprotect {
                CryptUnprotectData(
                    &data,
                    None,
                    Some(&entropy),
                    None,
                    None,
                    CRYPTPROTECT_UI_FORBIDDEN,
                    &mut output,
                )
            } else {
                CryptProtectData(
                    &data,
                    None,
                    Some(&entropy),
                    None,
                    None,
                    CRYPTPROTECT_UI_FORBIDDEN,
                    &mut output,
                )
            }
        };
        call.map_err(|e| {
            win_error(
                if unprotect {
                    "KEY_UNPROTECT"
                } else {
                    "KEY_PROTECT"
                },
                "key_file",
                e,
            )
        })?;
        if output.pbData.is_null() {
            return Err(error(
                "KEY_PROTECT_OUTPUT",
                "key_file",
                "DPAPI返回空数据",
                "核对Windows用户保护服务",
            ));
        }
        let result =
            unsafe { std::slice::from_raw_parts(output.pbData, output.cbData as usize).to_vec() };
        unsafe {
            std::ptr::write_bytes(output.pbData, 0, output.cbData as usize);
            let _ = LocalFree(Some(HLOCAL(output.pbData.cast())));
        }
        Ok(result)
    }
}
