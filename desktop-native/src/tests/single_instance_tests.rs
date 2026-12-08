use super::*;

/// 多用户/受限会话的名字口径：有 SID 时按用户分开，拿不到 SID 时退回旧名。
#[test]
fn the_instance_mutex_name_is_scoped_by_user_sid() {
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
        "Global\\FocusFlow.Native.P0",
        "SID 拿不到时退回旧名，行为与旧版一致"
    );
}
