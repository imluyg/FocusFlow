//! 插件授权：加载时的结论、用户授予/撤销，以及未加载条目的同一套算法。
//! 从 `manager/mod.rs` 的 `impl PluginManager` 分出（O1.2 impl 分块，逻辑未改）。

use super::*;

impl PluginManager {
    /// 这一次加载在授权这一头的结论，以及要不要走那道闸。
    ///
    /// 三档免拦，其余一律拦：
    /// · 内置与 `[plugins] legacy_layout` 那一档 —— 位置就是身份，内置模块免授权（3.7）；
    /// · `PLUGIN_API <= 1` 的老脚本 —— 方案 5 那张迁移表定的是"行为不变，不弹授权"，
    ///   而今天满盘的脚本都没写这一项，一上线就拦等于把所有存量插件一次停掉；
    ///   注意这一档是**插件自报的版本**换来的，不是宿主给的身份：不写就能绕开闸，
    ///   所以插件页必须念「不受权限约束」，别让读者以为只是接口旧；
    /// · 声明为空也不是"放行"：它的意思是"这份插件不该用任何要权限的能力"，
    ///   所以照样拦，只是页面上没有东西可授（[`permissions::Authorization::NothingToGrant`]）。
    ///
    /// `granted` 只从"哈希对得上"那两档来（`Granted` 与 `ContentChanged`）：
    /// 权限集合没变、只改过代码 ⇒ 授权保留（3.3 那条取舍），而这一份**不要求重新加载**。
    pub(super) fn authorization_for(
        source: PluginSource,
        api: u32,
        declared: &[String],
        stem: &str,
        bytes: &[u8],
    ) -> (permissions::Authorization, permissions::GateMode) {
        use permissions::Authorization as A;
        if source != PluginSource::User {
            return (A::Exempt, permissions::GateMode::Free);
        }
        if api <= 1 {
            return (A::LegacyApi, permissions::GateMode::Free);
        }
        let ph = permissions::permission_hash(declared);
        let ch = permissions::content_hash(bytes);
        let read = permissions::read_grants(stem);
        let authorization = permissions::authorize(None, declared, &ph, &ch, &read);
        let granted = matches!(authorization, A::Granted | A::ContentChanged);
        (authorization, permissions::GateMode::Enforce { granted })
    }

    /// 用户当场点「同意」：落一份 `grants.json`，并把这一份插件的闸翻开。
    ///
    /// **没加载的插件也能授权**（2026-11-04 的 GUI 屏证逮到的死锁）：API 2 的插件若在
    /// `init()` 里就调权限 API（脚手架正是这样），未授权会让 init 抛 `DENIED`、加载失败；
    /// 而「授权」按钮原先要求"已加载" —— 于是"要先授权才能加载、要先加载才能授权"。
    /// 未加载时按清单找到这一份文件，用**纯文本扫描**（不执行脚本）取声明：授权绑的是
    /// 权限集合与文件字节，这两样扫描都拿得到，而扫描不会因为没授权而失败。
    ///
    /// 已加载时仍用实例里那一份清单：那是这一份 VM 真正在读的东西。
    ///
    /// 交回的是页面上那一句话（授权之后插件页要当场改口，而不是等下一次重扫）。
    pub fn grant_plugin(&mut self, stem: &str) -> Result<String, String> {
        let loaded = self
            .plugins
            .values()
            .find(|p| Self::stem_of(&p.file_path) == stem)
            .map(|p| {
                (
                    p.manifest.permissions.clone(),
                    p.file_path.clone(),
                    Some(Arc::clone(&p.gate)),
                    p.source,
                    p.manifest.api,
                )
            });
        let (declared, path, gate, source, api) = match loaded {
            Some(found) => found,
            None => {
                let found = self
                    .discover()?
                    .into_iter()
                    .find(|d| Self::stem_of(&d.path) == stem)
                    .ok_or_else(|| {
                        format!("清单里没有「{stem}」：插件目录这一轮没扫到它，授权无处可绑")
                    })?;
                let manifest = Self::scan_meta(&found.path)?;
                let api = manifest.api;
                (manifest.permissions, found.path, None, found.source, api)
            }
        };
        // 与加载时同一把读手：包算包字节、单文件算文件字节 —— 两处各读一套的话，
        // 授权落下去的那份哈希与插件实际跑的那一份不是同一个对象。
        let (_, bytes) = package::read_script(&path).map_err(|e| {
            format!("读不出 {stem} 这一份文件（{e}）：授权绑的是它的字节，读不出就不落盘")
        })?;
        if declared.is_empty() {
            return Err(format!(
                "「{stem}」没在 PLUGIN_PERMISSIONS 里声明任何权限：没有要授权的东西"
            ));
        }
        let record = permissions::Grants {
            permission_hash: permissions::permission_hash(&declared),
            content_hash: permissions::content_hash(&bytes),
            granted: declared.clone(),
        };
        permissions::write_grants(stem, &record)
            .map_err(|e| format!("「{stem}」的授权没落盘（{e}）：屏上不说已授权"))?;
        // 没加载的那一档没有闸可翻：下一次加载会按刚落的 grants.json 重建它。
        if let Some(gate) = gate {
            gate.set_granted(true);
        }
        // 已加载实例的授权结论也要当场改口：`list_discovered` 对已加载条目读的是
        // `info.authorization`（加载那一刻算的），只翻闸不动它，插件页会一直写
        // "需要授权"、按钮也一直画着，用户只能重启才看得到改口。
        if let Some(p) = self
            .plugins
            .values_mut()
            .find(|p| Self::stem_of(&p.file_path) == stem)
        {
            p.authorization = Self::authorization_for(source, api, &declared, stem, &bytes).0;
        }
        Ok("已授权".to_string())
    }

    /// 撤销授权：删记录 + 把闸合上。与「停用插件」是两件事（停用不碰授权与数据）。
    pub fn revoke_plugin(&mut self, stem: &str) -> Result<String, String> {
        permissions::revoke_grants(stem)
            .map_err(|e| format!("「{stem}」的授权没撤销（{e}）：屏上不说已撤销"))?;
        if let Some(p) = self
            .plugins
            .values_mut()
            .find(|p| Self::stem_of(&p.file_path) == stem)
        {
            p.gate.set_granted(false);
            // 撤销之后行上要写"需要授权"，不能继续念加载时那份"已授权"。
            p.authorization = permissions::Authorization::NotGranted;
        }
        Ok(permissions::Authorization::NotGranted.note())
    }

    /// 没加载的那一条也念同一句话：规则共用 [`Self::authorization_for`]，差别只是这里现读一次文件。
    ///
    /// 为什么值得为未加载的那条也算：停用的插件页面上要写清它要哪些权限、授没授过，
    /// 用户重新启用时才知道自己点的是什么；两处各算一遍就会分家（本仓为 `PLUGIN_NAME`
    /// 那件事钉过同一条判据）。
    pub(super) fn authorization_at(
        source: PluginSource,
        manifest: &PluginManifest,
        path: &Path,
    ) -> permissions::Authorization {
        use permissions::Authorization as A;
        if source != PluginSource::User {
            return A::Exempt;
        }
        if manifest.api <= 1 {
            return A::LegacyApi;
        }
        match std::fs::read(path) {
            Ok(bytes) => {
                Self::authorization_for(
                    source,
                    manifest.api,
                    &manifest.permissions,
                    &Self::stem_of(path),
                    &bytes,
                )
                .0
            }
            Err(e) => A::Undetermined(format!("这一份文件读不出来（{e}）")),
        }
    }
}
