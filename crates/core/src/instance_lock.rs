//! 原生端单实例互斥体的命名（desktop-native 启动抢锁、CLI --reset/--restore 做破坏性操作前检查）。
//!
//! 名字规则只能有一份：原生端改成按当前用户 SID 区分（`Global\FocusFlow.Native.P0.<SID>`，
//! Global 建不出来回退 Local\，自动验收可用 FOCUSFLOW_INSTANCE_SUFFIX 加后缀）之后，
//! CLI 仍去抢无后缀的 Global\FocusFlow.Native.P0 —— 它永远抢得到，也就永远拦不住
//! 正在运行的原生程序。两边共用本模块的命名与 SID 读取。

/// 按用户 SID 拼互斥体名；SID 拿不到时退回不带后缀的旧名。
pub fn instance_mutex_name(scope: &str, sid: Option<&str>) -> String {
    match sid {
        Some(sid) => format!("{scope}\\FocusFlow.Native.P0.{sid}"),
        None => format!("{scope}\\FocusFlow.Native.P0"),
    }
}

/// 自动验收钩子：给互斥体名追加 .suffix；空串视为未设（否则名字会多出一个点）。
pub fn instance_name_with_suffix(name: String, tag: Option<&str>) -> String {
    match tag.filter(|t| !t.is_empty()) {
        Some(tag) => format!("{name}.{tag}"),
        None => name,
    }
}

/// 环境变量里的实例后缀（trim 后非空）；未设或纯空白返回 None。
pub fn instance_suffix_from_env() -> Option<String> {
    std::env::var("FOCUSFLOW_INSTANCE_SUFFIX")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

/// 当前进程用户的 SID 字符串（S-1-5-21-…）。拿不到就 None。
#[cfg(windows)]
pub fn current_user_sid_string() -> Option<String> {
    use windows::core::PWSTR;
    use windows::Win32::Foundation::{CloseHandle, LocalFree, HANDLE, HLOCAL};
    use windows::Win32::Security::Authorization::ConvertSidToStringSidW;
    use windows::Win32::Security::{GetTokenInformation, TokenUser, TOKEN_QUERY, TOKEN_USER};
    use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
    unsafe {
        let mut token = HANDLE::default();
        OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).ok()?;
        let mut len = 0u32;
        let _ = GetTokenInformation(token, TokenUser, None, 0, &mut len);
        if len == 0 {
            let _ = CloseHandle(token);
            return None;
        }
        let mut buf = vec![0u8; len as usize];
        let got = GetTokenInformation(
            token,
            TokenUser,
            Some(buf.as_mut_ptr() as *mut core::ffi::c_void),
            len,
            &mut len,
        );
        let _ = CloseHandle(token);
        got.ok()?;
        // Vec<u8> 只保证按 1 对齐，TOKEN_USER 需要指针对齐：按未对齐读，避免 UB。
        let user = std::ptr::read_unaligned(buf.as_ptr() as *const TOKEN_USER);
        let mut wide = PWSTR::null();
        ConvertSidToStringSidW(user.User.Sid, &mut wide).ok()?;
        let mut n = 0usize;
        while *wide.0.add(n) != 0 {
            n += 1;
        }
        let text = String::from_utf16_lossy(std::slice::from_raw_parts(wide.0, n));
        let _ = LocalFree(Some(HLOCAL(wide.0 as *mut _)));
        Some(text)
    }
}

/// 非 Windows 平台没有 SID，也就没有原生端单实例锁。
#[cfg(not(windows))]
pub fn current_user_sid_string() -> Option<String> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_scoped_by_sid_and_only_suffixed_when_set() {
        let sid = "S-1-5-21-1111-2222-3333-1001";
        assert_eq!(
            instance_mutex_name("Global", Some(sid)),
            format!("Global\\FocusFlow.Native.P0.{sid}")
        );
        assert_eq!(
            instance_mutex_name("Local", Some(sid)),
            format!("Local\\FocusFlow.Native.P0.{sid}")
        );
        assert_eq!(
            instance_mutex_name("Global", None),
            "Global\\FocusFlow.Native.P0"
        );
        let base = "Global\\FocusFlow.Native.P0.S-1".to_string();
        assert_eq!(instance_name_with_suffix(base.clone(), None), base);
        assert_eq!(instance_name_with_suffix(base.clone(), Some("")), base);
        assert_eq!(
            instance_name_with_suffix(base.clone(), Some("uiacc")),
            format!("{base}.uiacc")
        );
    }

    #[cfg(windows)]
    #[test]
    fn the_current_user_has_a_sid_string() {
        let sid = current_user_sid_string().expect("正常登录会话应能读到用户 SID");
        assert!(sid.starts_with("S-1-"), "SID 形态不对: {sid}");
    }
}
