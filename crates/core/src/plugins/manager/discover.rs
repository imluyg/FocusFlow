//! 插件发现：两处目录与回滚开关、清单（带来源）与元数据扫描。
//! 从 `manager/mod.rs` 的 `impl PluginManager` 分出（O1.2 impl 分块，逻辑未改）。

use super::*;

impl PluginManager {
    /// `[plugins] legacy_layout`：回滚开关。`true` = 只扫旧的平铺目录 `app_dir/plugins/`，
    /// 忽略数据目录，行为退回目录分离之前那一版（runbook 12.4）。保留一个版本，之后连分支一起删。
    pub(super) fn legacy_layout(&self) -> bool {
        self.config.get_bool("plugins", "legacy_layout", false)
    }

    /// 这一轮真正被扫的插件目录：内置在程序目录、用户在数据目录；回滚开关打开时只剩旧目录一处。
    ///
    /// 顺序就是身份的顺序：内置在前。同名的两条（用户把内置脚本复制了一份放进数据目录）
    /// 以程序目录那份为准 —— 内置模块随包发布、升级覆盖，这是它唯一的权威来源。
    ///
    /// 热重载线程与"文件还在不在"的检查都从这里取目录，所以它必须和 [`Self::discover`]
    /// 同一把尺子：两处各说一套，就会出现"清单在 A、监视在 B"的错位。
    pub(super) fn plugin_dirs(&self) -> Vec<PathBuf> {
        paths::plugin_scan_dirs(self.legacy_layout())
    }

    /// 文件名（不含扩展名）：启用/停用配置的键。
    /// 用文件名而非 PLUGIN_NAME——后者插件作者可随时改，改了配置就失配。
    pub fn stem_of(path: &Path) -> String {
        path.file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("plugin")
            .to_string()
    }

    /// 已停用的插件文件名列表（config.ini `[plugins] disabled`，逗号分隔）。
    pub(super) fn disabled_list(&self) -> Vec<String> {
        self.config
            .get_or("plugins", "disabled", "")
            .split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect()
    }

    /// 该插件文件是否被停用。
    pub fn is_disabled(&self, stem: &str) -> bool {
        self.disabled_list().iter().any(|s| s.as_str() == stem)
    }

    /// 启用/停用插件（按文件名）。
    ///
    /// 停用会卸载已加载实例并调用其 cleanup；启用会立即加载。
    ///
    /// 返回值只表示**这次操作本身有没有做成**。`config.set` 只把改动排进 300ms 去抖的
    /// 持久化队列、永远返回 Ok，所以"写配置失败"那个分支是死代码 —— 它原先返回的是
    /// "操作后的启用状态"，于是**停用成功**时给出 false，调用方一句 `if !ok` 把成功
    /// 报成了「写入插件启用状态失败」（0a85386）。现在只有"启用但加载失败"才给 Err，
    /// 附带插件自己报的原因：那是真失败，而前端一直把 Ok 当成功弹「插件已启用」。
    pub fn set_enabled(&mut self, stem: &str, enabled: bool) -> Result<(), String> {
        // `stem` 会原样拼进 config.ini 的 `[plugins] disabled`（逗号分隔，写盘不做转义），
        // 而它是 IPC 传上来的字符串：名字里带一个 `,` 就能顺手停用别的插件，带换行的
        // 能往配置里注入任意 INI 行。只接受插件目录里真实存在的文件名。
        if stem.contains(',') || stem.contains('\n') || stem.contains('\r') {
            // 光"存在于磁盘"挡不住带逗号的文件名 —— 它自己就能把列表撑成两项，
            // 于是下一次启动会把别的插件一起"点亮"。这种文件直接不认。
            tracing::error!("插件名不能含逗号/换行（会破坏 [plugins] disabled 列表）: {stem}");
            return Err(format!("插件名不合法（含逗号或换行）: {stem}"));
        }
        if stem.trim() != stem {
            // `[plugins] disabled` 是逗号分隔的裸值，读回来时会 trim：写进去的 `" sp"`
            // 读出来是 `"sp"`，于是"停用"当场卸了、重启又加载回来（页面还写着已启用）。
            tracing::error!("插件名前后带空格，停用列表表示不了: {stem:?}");
            return Err(format!(
                "插件名前后带空格（{stem:?}）：停用列表按逗号分隔、读的时候会去掉首尾空格，\
                 表示不了这个名字 —— 请把文件改个名再启用/停用"
            ));
        }
        // 扫一次，两次判断共用同一份清单：原先这里扫一遍、启用时再扫一遍，
        // 目录正在被整份替换时两半能各读到不同的东西（前一半说"在"、后一半找不到那个文件，
        // 于是配置写了、插件却没加载，页面还报成功）。
        // 拿的是带来源的那一份（`discover`）而不是只带路径的 `discover_paths`：
        // 「启用一个用户插件」必须按用户视图加载，把来源在这一站丢掉就等于从这条入口
        // 给回内置专属 API —— 而这条正是插件页上那颗「启用」。
        let files = self.discover()?;
        if !files.iter().any(|f| Self::stem_of(&f.path) == stem) {
            // 以前这里是 `return Ok(())`：命令层把 Ok 当成功，前端弹「插件已启用」，
            // 而配置一个字没改 —— 对着一个不存在的插件报成功。
            let reason = missing_plugin_reason(&self.plugin_dirs(), stem);
            tracing::warn!("启用插件被拒（{stem}）: {reason}");
            return Err(reason);
        }
        let mut list = self.disabled_list();
        if enabled {
            list.retain(|s| s.as_str() != stem);
        } else if !list.iter().any(|s| s.as_str() == stem) {
            list.push(stem.to_string());
        }
        // 这一笔要问得出结局：`config::set` 恒回 `Ok(())`（真写盘的是另一头的去抖线程），
        // 那个 `if let Err` 从来没有活过，而调用方（`desktop-native` 的 `toggle_plugin`）
        // 把 `Ok` 念成「插件 X 已启用/停用」—— 屏上说完，下一次启动全都回到文件里那一档。
        // 启用/停用是用户点一下的手势，当场落盘问一次才说得上"记住了"。
        //
        // 写不进去也**不许早返回**：`set_now` 已经把内存里那一档改了（配置的契约是
        // "这次运行按新的来、盘上可能还是旧的"），早返回只会让插件继续跑，而页面重扫
        // 之后读的是内存、写着「已停用」—— 屏上说停，手上还在收按键。
        let action = if enabled { "启用" } else { "停用" };
        let save_error = match self.config.set_now("plugins", "disabled", &list.join(",")) {
            Ok(()) => None,
            Err(e) => {
                tracing::error!("写入插件{action}状态失败 ({stem}): {e}");
                Some(format!(
                    "插件「{stem}」的{action}状态没写进 config.ini（{e}）：\
                     本次运行已按{action}生效，重启会回到文件里那一档"
                ))
            }
        };
        if enabled {
            // 只有当前未加载时才加载，避免重复初始化
            let already = self
                .plugins
                .values()
                .any(|p| Self::stem_of(&p.file_path) == stem);
            if !already {
                if let Some(found) = files.iter().find(|f| Self::stem_of(&f.path) == stem) {
                    if let Err(e) = self.try_load(&found.path, found.source) {
                        tracing::warn!("启用插件失败 ({stem}): {e}");
                        return Err(format!("插件已记录为启用，但加载失败：{e}"));
                    }
                }
            }
        } else {
            // 先取出名字再卸载：避免在 if-let 条件里持有不可变借用、体内又要 &mut self
            let name = self
                .plugins
                .values()
                .find(|p| Self::stem_of(&p.file_path) == stem)
                .map(|p| p.manifest.name.clone());
            if let Some(n) = name {
                self.unload_plugin(&n);
            }
        }
        match save_error {
            Some(why) => Err(why),
            None => Ok(()),
        }
    }

    /// 列出目录中所有插件（含已停用的），停用的不执行其代码。
    ///
    /// 已加载的插件直接取内存中的信息，避免重复执行其顶层代码；
    /// 未加载的（停用或加载失败）才读取元数据。
    ///
    /// 目录读不出来时回 `Err(原因)`：那一页的空列表原本既可能是"真没插件"也可能是
    /// "整个目录读不动"，而前端只有一种画法（「暂无插件」）。现在错误由命令层交给页面，
    /// 页面上两种结局长得不一样。
    pub fn list_discovered(&self) -> Result<Vec<DiscoveredPlugin>, String> {
        let disabled = self.disabled_list();
        Ok(self
            .discover()?
            .into_iter()
            .map(|found| {
                let path = found.path;
                let source = found.source;
                let stem = Self::stem_of(&path);
                let enabled = !disabled.iter().any(|s| s.as_str() == stem);
                if let Some(info) = self
                    .plugins
                    .values()
                    .find(|p| Self::stem_of(&p.file_path) == stem)
                {
                    // 两条失败要分开说，而且**都得说**：
                    //   · `info.error` —— 这个实例上一次跑坏了（视图/初始化炸了）；
                    //   · `load_errors[stem]` —— 最近一次（热）重载失败，旧那份还在跑。
                    // 过去这里只读前者，于是"存进一个语法错的版本"这条最常见的手势在
                    // 插件页上是一片安静：热重载的返回值只进日志、`plugins-reloaded`
                    // 照发、`try_load` 的文档（见它自己那段注释）承诺的"插件页多一条
                    // 加载失败原因"根本兑不了现 —— 而用户看到的现象是"我改了文件没生效"。
                    let mut reasons: Vec<String> = Vec::new();
                    if let Some(e) = &info.error {
                        reasons.push(format!("上次运行出错：{e}"));
                    }
                    if let Some(e) = self.load_errors.get(&stem) {
                        // "界面跑的还是改之前那份"只在**真有**旧实例时成立；从未加载成功过
                        // 的那一份没有旧代码在跑，照原句说是假话。
                        reasons.push(if info.loaded {
                            format!("最近一次重载失败：{e}（界面跑的还是改之前那份）")
                        } else {
                            format!("加载失败（未在运行）：{e}")
                        });
                    }
                    return DiscoveredPlugin {
                        manifest: info.manifest.clone(),
                        file: stem,
                        enabled,
                        loaded: info.loaded,
                        source,
                        authorization: info.authorization.clone(),
                        slow: self.view_is_slow(&info.manifest.name),
                        note: None,
                        error: if reasons.is_empty() {
                            None
                        } else {
                            Some(reasons.join("；"))
                        },
                    };
                }
                match Self::scan_meta(&path) {
                    Ok(manifest) => {
                        // 未加载的那一条也要念得出这一句，且与加载那一条同一个规则：
                        // 插件页上「需要授权」与「已授权」的区别就是用户点不点那一颗按钮，
                        // 两处算得不一样会先看到一句假话、再看到一次被拒。
                        let authorization = Self::authorization_at(source, &manifest, &path);
                        let note = Self::load_note(
                            &self.pending,
                            &stem,
                            source,
                            &manifest,
                            enabled,
                            false,
                        );
                        DiscoveredPlugin {
                            manifest,
                            file: stem.clone(),
                            enabled,
                            loaded: false,
                            source,
                            authorization,
                            slow: false,
                            note,
                            // 没加载、但加载失败过：原因得显示出来，不能只剩"未加载"
                            error: self.load_errors.get(&stem).cloned(),
                        }
                    }
                    Err(e) => DiscoveredPlugin {
                        // 读不出来时名字仍回退成文件名，但那几个字段一律留空、不当"1.0"报出去：
                        // 插件页这一行说的是"这份文件我没能读全"，不是"它自述版本是 1.0"。
                        manifest: PluginManifest {
                            name: stem.clone(),
                            desc: String::new(),
                            version: String::new(),
                            author: String::new(),
                            ..PluginManifest::default()
                        },
                        file: stem,
                        enabled,
                        loaded: false,
                        source,
                        // 清单问不出，授权就也问不出：这一格不许折成"没授权过"，
                        // 否则用户会去点一颗本来就不该出现的「授权」按钮。
                        authorization: if source == PluginSource::User {
                            permissions::Authorization::Undetermined(format!("清单读不出来（{e}）"))
                        } else {
                            permissions::Authorization::Exempt
                        },
                        slow: false,
                        note: None,
                        error: Some(e),
                    },
                }
            })
            .collect())
    }

    /// 扫两处插件目录并**带上来源**：内置在 `app_dir/plugins/builtin/`、用户在 `data_dir/plugins/`。
    ///
    /// 为什么要分两处（3.1）：内置模块是程序的一部分（重装即恢复、不进备份、也不该由用户改），
    /// 用户自己装的插件是用户数据（要能写、要跟着"更改数据文件夹"一起搬、要进备份）。
    /// 混在程序目录里则三条都反着来：安装版写 Program Files 要管理员权限、升级会清掉用户插件、
    /// 备份扫程序目录。
    ///
    /// 身份**由位置决定**，不看脚本里写了什么常量 —— 否则一个脚本自述 `PLUGIN_KIND = "builtin"`
    /// 就能绕过授权。这里交出的 `source` 就是那份身份，插件页两栏分组（P0 第 8 步）用它。
    ///
    /// 旧目录 `app_dir/plugins/*.lua` 在这条路上不是清单来源，只是**迁移的源**：
    /// 先按 12.2 把用户插件复制进数据目录（只复制、同名不覆盖、失败只记 error），
    /// 再由数据目录进清单。`[plugins] legacy_layout = true` 是唯一读旧目录清单的分支。
    ///
    /// **目录读不出来时交回原因，不交回空清单**：空清单从此只有一种含义 —— 这些目录读全了、
    /// 里面确实没有 .lua。以前是 `.unwrap_or_default()`：`plugins` 被建成同名文件、整份放在
    /// 断线的网盘上、或替换目录的那一刻，插件页显示「暂无插件」而 5 个插件都还在盘上，
    /// 日志里一个字都没有；点启用还会得到一句假原因「插件文件不存在」。
    /// 半份清单比没清单更难解释，所以任一目录读不出来就整体交 Err。
    pub fn discover(&self) -> Result<Vec<Discovered>, String> {
        // 扫哪几处只在 `paths::plugin_scan_dirs` 说一次：插件页那一行「目录」读的是同一份。
        // 这里再列一遍目录的话，两处会各说一套 —— 变异探针把内置目录从那把尺子里摘掉，
        // 行为用例照样绿，而屏上告诉用户的目录已经和清单来的不是同一处（那就是"照屏上放的
        // 地方放下去不加载"）。身份按位置算，见 [`Self::source_at`]。
        let legacy = self.legacy_layout();
        let dirs = paths::plugin_scan_dirs(legacy);
        if legacy {
            // 只有真要用旧目录的人才建它（新布局不建程序目录那一格：安装版写不进去，
            // 而这些函数会被每秒的清单扫描调到，建不出的 warn 会变成日志噪声）。
            if let Some(dir) = dirs.first() {
                std::fs::create_dir_all(dir).ok();
            }
        } else {
            run_legacy_migration(&paths::plugins_dir(), &paths::plugins_user_dir());
        }
        let mut errors: Vec<String> = Vec::new();
        let mut out: Vec<Discovered> = Vec::new();
        // 判重按 Windows 的身份算（忽略大小写、吞掉结尾的点/空格），不按字符串相等：
        // 内置 `stats_overview.lua` 与用户 `STATS_OVERVIEW.lua` 在盘上能共存（两处目录），
        // 但状态目录 `state/<stem>/` 实际是同一格 —— 放行两份就是共享存储与授权。
        let mut seen: Vec<String> = Vec::new();
        for (index, dir) in dirs.iter().enumerate() {
            let source = Self::source_at(index, legacy);
            let files = match list_plugin_files(dir) {
                Ok(files) => files,
                Err(e) => {
                    errors.push(e);
                    Vec::new()
                }
            };
            for path in files {
                let stem = Self::stem_of(&path);
                // 非法 stem 先出局，再参与判重：否则 `p..lua` 按字节序排在 `p.lua` 前面，
                // 会先把 `p` 这一格占了，把真正能用的那份挡在清单外。
                if !paths::is_safe_state_stem(&stem) {
                    if notice_once(&format!("unsafe-stem:{}", path.display())) {
                        tracing::warn!(
                            "{stem} 不能当插件标识（不许带路径分隔、..，结尾不许是点或空格）：\
                             这一份（{}）不加载，它在 Windows 上会和别的插件落到同一格状态目录",
                            path.display()
                        );
                    }
                    continue;
                }
                let key = paths::state_stem_collision_key(&stem);
                if seen.contains(&key) {
                    // 同名只认先那一支（内置在前）。不报出来的话，用户看到的是"我放了一份但
                    // 插件页没多一条"，而这一句在日志里本来该有原因。
                    if notice_once(&format!("shadowed:{}:{}", source.label(), path.display())) {
                        tracing::warn!(
                            "{stem} 与前一处目录里的插件在 Windows 上算同一个名字（忽略大小写、\
                             结尾的点/空格）：这一份（{}，{}插件）不加载 —— 两处会共用同一格\
                             状态目录。内置模块以随包那一份为准，想跑自己改的那份请换个文件名",
                            path.display(),
                            source.label()
                        );
                    }
                    continue;
                }
                seen.push(key);
                out.push(Discovered { path, source });
            }
        }
        if !errors.is_empty() {
            return Err(errors.join("；"));
        }
        Ok(out)
    }

    /// 位置决定身份（3.1）：回滚分支里只有一处旧目录；新布局是那两处的顺序就是身份的顺序，
    /// 那份顺序写在 `paths::plugin_scan_dirs` 里，这里只按位次翻译。
    fn source_at(index: usize, legacy_layout: bool) -> PluginSource {
        if legacy_layout {
            return PluginSource::Legacy;
        }
        if index == 0 {
            PluginSource::Builtin
        } else {
            PluginSource::User
        }
    }

    /// [`Self::discover`] 的"只要路径"投影 —— 不需要身份的调用方用这一条。
    ///
    /// 刻意不另扫一遍目录：两处各扫会出现"清单与来源对不上"，而这份清单的每一个消费者
    /// 要么只要路径、要么两者都要。
    pub fn discover_paths(&self) -> Result<Vec<PathBuf>, String> {
        Ok(self.discover()?.into_iter().map(|d| d.path).collect())
    }

    /// 只做文本扫描读元数据，**不执行插件代码**：交出完整清单 [`PluginManifest`]。
    ///
    /// `list_discovered` 原先回退到 `read_meta`，而 `read_meta` 是 `exec()` 整段脚本再取
    /// 全局变量 —— 于是「已停用」的插件每开一次插件管理页、每来一次 `plugins-reloaded`
    /// 都要在主线程上把顶层代码跑一遍（只有指令数上限兜着），与 `mod.rs` 里
    /// 「停用的不执行其代码」这句承诺正好相反，也白跑了加载失败那批的顶层代码。
    /// 这 9 个字段本来就是给人看的字面量（字符串 / 整数 / 字符串数组），扫一行足够；
    /// 真正要执行顶层代码的加载路径照旧用 `read_meta`。**新增声明字段不许在这条路上开口子
    /// 去 exec**：方案 3.3 要的正是「已停用的插件也不执行脚本代码」。
    ///
    /// **判据必须与 `read_meta` 的实际口径一致**（扫出来的名字 = 加载后的名字），
    /// 否则插件管理页会拿一个假名字当键用：那页的「打开」按钮传的就是列表里的
    /// `p.manifest.name`（原生端同一条路：`desktop-native/src/main.rs` 拿这一行的名字点
    /// `open_plugin_view`），名字对不上
    /// 就是点一次报一次「插件未提供视图」。所以要挡掉两类假命中：
    /// `--[[ ]]` 块注释里被注释掉的旧值、函数体里缩进的同名局部赋值。
    /// 规则写在 [`top_level_string_assign`] 与 [`strip_lua_non_code`] 里：
    /// 先把注释和长字符串整段抹成空格，再只认**从第 0 列起**正好是
    /// `KEY = "字面量"` 的行（`local KEY = …` 也不算 —— 那根本不会成为全局变量）。
    pub(super) fn scan_meta(path: &Path) -> Result<PluginManifest, String> {
        // 单文件与包走同一条读手：页面上读到的名字必须与真正加载的那一份是同一个人写的。
        let (text, _) = package::read_script(path)?;
        Ok(Self::scan_meta_source(&text, path))
    }

    /// `scan_meta` 的全部判定（读文件之外的那部分，单独拿出来才测得动）。
    pub(super) fn scan_meta_source(text: &str, path: &Path) -> PluginManifest {
        let stem = Self::stem_of(path);
        build_manifest(declared_fields(text, &stem, &format!("扫描 {stem}")))
    }

    /// 从 Lua 脚本读取元数据（不执行 init）。
    pub(super) fn read_meta(&self, path: &Path) -> Result<PluginMeta, String> {
        let lua = Self::create_sandboxed_lua().map_err(|e| e.to_string())?;
        self.apply_lua_limits(&lua);
        // 只注册空的 focusflow 占位表，避免扫描阶段触发宿主单例副作用；
        // 真正的宿主 API 在 load_plugin 时才注册。
        {
            let placeholder = lua.create_table().map_err(|e| e.to_string())?;
            lua.globals()
                .set("focusflow", placeholder)
                .map_err(|e| e.to_string())?;
        }
        let (script, _) = package::read_script(path)?;
        lua.load(&script)
            .set_name(
                path.file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("plugin"),
            )
            .exec()
            .map_err(|e| format!("Lua 执行失败: {e}"))?;

        let globals = lua.globals();
        // 只认 Lua 字符串：`PLUGIN_MIN_APP = 123` 在加载侧会被 `lua_tostring` 折成 "123"，
        // 而扫描侧根本读不出它（值不是引号串）—— 两侧就会交出两份清单（第一条用例就是这么红的）。
        // 折成"没声明"才是两边的共同答案。
        let gstr = |key: &str| -> Option<String> {
            match globals.get::<mlua::Value>(key).ok()? {
                mlua::Value::String(s) => Some(s.to_string_lossy()),
                _ => None,
            }
        };
        // 整数只认 Lua 的整数（`PLUGIN_API = 2`）：写成 `2.0` 或 `"2"` 都不算声明。
        // 这不是苛刻，是为了和扫描侧的 `top_level_int_assign`（只认裸十进制）折回同一个缺省值
        // —— 一侧认、另一侧不认，插件页就会显示一个值而跑起来是另一个值。
        let gint = |key: &str| -> Option<i64> { globals.get::<i64>(key).ok() };
        let gperms = || -> Option<Vec<String>> {
            let t = globals.get::<mlua::Table>("PLUGIN_PERMISSIONS").ok()?;
            // 只取数组部分的字符串项：`{ "a", b }` 里的 `b` 是个变量，扫描侧同样取不到它。
            let mut out = Vec::new();
            for item in t.sequence_values::<mlua::String>().flatten() {
                out.push(item.to_string_lossy());
            }
            Some(out)
        };
        let name = gstr("PLUGIN_NAME").unwrap_or_else(|| {
            path.file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("plugin")
                .to_string()
        });
        let has_fn = |key: &str| -> bool { globals.get::<mlua::Function>(key).is_ok() };

        Ok(PluginMeta {
            manifest: build_manifest(DeclaredFields {
                name,
                desc: gstr("PLUGIN_DESC"),
                version: gstr("PLUGIN_VERSION"),
                author: gstr("PLUGIN_AUTHOR"),
                api: gint("PLUGIN_API"),
                permissions: gperms(),
                refresh_ms: gint("PLUGIN_REFRESH_MS"),
                lifecycle: gstr("PLUGIN_LIFECYCLE"),
                min_app: gstr("PLUGIN_MIN_APP"),
                where_: format!(
                    "加载 {}",
                    path.file_stem()
                        .and_then(|s| s.to_str())
                        .unwrap_or("plugin")
                ),
            }),
            has_init: has_fn("init"),
            has_view: has_fn("get_view"),
        })
    }
}
