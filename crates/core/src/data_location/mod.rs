//! 数据目录的迁移：把 `data/` + `backup/` 整体搬到用户另选的目录。
//!
//! 程序目录与数据目录的分工见 [`crate::paths::data_home`]。把数据挪出去这件事，产品上
//! 刻意**不做运行中热切换** —— 写线程持长连接、只读连接是线程本地按路径缓存的，
//! 备份/采样/统计这些常驻线程又随时惰性重解析路径；一旦中途改指向，同一次运行里就会有
//! 一半线程写旧目录、一半写新目录，数据静默分裂，比不切换更糟。
//!
//! 所以搬运分成两步、跨一次重启：点按钮的那个进程只写配置（新 `data_home` +
//! `data_migrate_from` 标记）然后重启；**新进程**在开库之前按标记把旧目录搬过来
//! （见 [`run_pending_migration`]）。这样旧进程是把自己那套写完整、备份完整才死的，
//! 搬走的就是完整结果，不会留下一个"看着还在被用、其实早就停了"的旧目录。
//!
//! 删源只发生在复制成功**且逐文件核对通过**之后；任何一步没成，源侧原封不动、标记留着
//! 下次重试。

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use crate::paths;

/// 复制结果汇总。
#[derive(Debug, Default)]
pub struct CopySummary {
    /// 复制过去的文件数
    pub copied: usize,
    /// 实际复制的字节数
    pub bytes: u64,
    /// 两边同大小、无需再搬而跳过的文件
    pub skipped_existing: Vec<String>,
    /// 目标里原有、已被改名留档的文件（供 UI 告诉用户去哪儿找）
    pub backed_up: Vec<String>,
    /// 出错项（不中断整体：一条错误说明一项）
    pub errors: Vec<String>,
}

impl CopySummary {
    /// 有没有出错（调用方据此决定该不该改写配置并重启）。
    pub fn has_errors(&self) -> bool {
        !self.errors.is_empty()
    }
}

/// 当前生效的数据根目录（`data/`、`backup/` 挂在它下面）。
pub fn current_data_home() -> PathBuf {
    paths::data_home()
}

/// 改数据目录之前的体检：目标是不是同一个目录、有没有选进正在被搬的子树里、
/// 以及**现在**建不建得出来。
///
/// 校验一次"更改数据目录"的目标是否可用。`src` 是**当前**数据根，由调用方交进来。
///
/// `src` 以前是这里自己现读 `paths::data_home()`：那是第二个读点。当年的调用方（旧桌面端
/// 那条 `change_data_dir`）前一行刚用 `current_data_home()` 算出要搬走的
/// 源目录，转天校验时读的却是另一个时刻解析出来的值 —— 两次解析中间只要有人
/// `force_data_home`/换过 app_dir，校验的就是一个根本不会被搬运的目录。现在两边
/// 用的是同一个串，一把尺子。
///
/// 这一步必须存在，是因为"选了不合法的目录"原本要等到重启后新进程搬运时才暴露，
/// 而那时界面早没了 —— 用户看到的就只是"点了没反应、数据还在原地"（实测就是这样：
/// 他选了 `程序目录\123`，被判定误杀，错误只躺在日志里）。提前判一次，
/// 报错就能当场显示在设置页上。
pub fn validate_new_data_home(src: &Path, dst: &Path) -> Result<(), String> {
    guard_destination(src, dst)?;
    std::fs::create_dir_all(dst)
        .map_err(|e| format!("目标目录建不出来（{}）: {e}", dst.display()))?;
    // 目标里除了 data / backup 之外还有别的东西就拒绝：往装着旧版 FocusFlow 的
    // 目录里搬是正常的，但那里已经有无关文件时，搬运结果和用户的预期不一致，
    // 而且事后很难分清哪份是谁的。
    // 单个条目读不动也一并算"看不清这个目录"：那正是会漏掉一个陌生名字的地方。
    let listing = std::fs::read_dir(dst).and_then(|it| {
        it.map(|entry| {
            let entry = entry?;
            let name = entry.file_name().to_string_lossy().to_string();
            // 同名普通文件不是迁移子目录：后面 create_dir_all/read_dir 会在它上面失败，
            // 而这里若只看名字就会放行，直到重启迁移时才留下半成品。
            // 用跟随链接的 metadata：指向目录的 junction/符号链接仍是可用的子目录。
            let is_dir = std::fs::metadata(entry.path())?.is_dir();
            Ok((name, is_dir))
        })
        .collect::<Result<Vec<(String, bool)>, std::io::Error>>()
    });
    strangers_verdict(listing, dst)
}

/// 「目标目录里有没有无关内容」这条校验的结论。抽成纯函数是为了钉住**读不出来**那一支：
///
/// 原先写的是 `if let Ok(it) = std::fs::read_dir(dst)` —— 读失败时段落直接落空，
/// 名单是空的 ⇒ 校验"通过"。可这条校验存在的唯一理由就是"搬进去之前先看清那里有什么"，
/// 看不清的时候放行，等于在最该停手的形态下把一整年数据搬进一个读不动的目录，
/// 而界面只会显示"已经安排好了"。刚 `create_dir_all` 成功、下一步就列不出来，
/// 是受限 ACL、被杀软握着、或那个位置被同步盘换成了别的东西的真实形态 ⇒ 保守做法是停下来问。
fn strangers_verdict(
    listing: Result<Vec<(String, bool)>, std::io::Error>,
    dst: &Path,
) -> Result<(), String> {
    let names = match listing {
        Err(e) => {
            return Err(format!(
                "目标目录（{}）建好了却读不出里面有什么: {e} —— 请换一个能正常打开的文件夹再试",
                dst.display()
            ))
        }
        Ok(names) => names,
    };
    let mut strangers: Vec<String> = names
        .into_iter()
        .filter(|(name, is_dir)| !(is_migration_subdir(name) && *is_dir))
        .map(|(name, _)| name)
        .collect();
    if strangers.is_empty() {
        return Ok(());
    }
    strangers.sort();
    strangers.truncate(6);
    Err(format!(
        "目标目录里已经有别的内容（{}），请换一个空的或新建的文件夹",
        strangers.join(", ")
    ))
}

/// `data` / `backup` 是搬运自己的产物。Windows 的文件名大小写不敏感（`Data` 与
/// `data` 是同一格目录），比对也要按同一口径折小写，否则合法目标会被当成"别的内容"。
fn is_migration_subdir(name: &str) -> bool {
    if cfg!(windows) {
        let lower = name.to_ascii_lowercase();
        lower == "data" || lower == "backup"
    } else {
        name == "data" || name == "backup"
    }
}

/// 把 `src_root` 下的 `data/` 与 `backup/` 复制到 `dst_root` 的对应子目录。
///
/// 目标已存在的同名文件：同大小就跳过（重复点一次"更改"不该把刚复制好的库再搬
/// 一遍，白白搬一年数据）；大小不同说明目标那份是**别的东西**（用户选了个装着
/// 旧版 FocusFlow 的目录是很常见的），先把它改名留档再写，绝不静默覆盖 ——
/// 源目录本来就一字不动地留着，但目标里原有的那份没有第二份副本。
/// `data/` 与 `backup/` 这两棵「在不在、是不是目录」的三态。
///
/// 立它的原因：两处过去都写 `!dir.is_dir() ⇒ continue`，而 `Path::is_dir()` 对**任何**一次
/// 失败都回 `false` —— 包括那个自指/成环的目录 junction（本机现量 os error 1921）、
/// 移动盘休眠、同步盘正握着。于是"这一棵问不出"与"旧目录本来没有这一棵"在两条链上
/// 都长成同一个"跳过"：复制那一步交回 `copied: 0` 且零错误，核对那一步压根没往那棵里看，
/// `remove_source_trees` 就把用户的全部历史删掉，回执念的却是「迁移完成」。
/// 只有 `NotFound` 才算确认没有 —— 与 `is_confirmed_absent`、`queries::year_db_presence`
/// 同一把尺子。
enum Subtree {
    /// 是目录，往里走
    Dir,
    /// 确认这一棵没有（或那儿是个普通文件，本来不该当子树搬）
    Absent,
    /// 这一刻问不出，原因带回去
    Unknown(String),
}

fn subtree_of(dir: &Path) -> Subtree {
    match std::fs::metadata(dir) {
        Ok(m) if m.is_dir() => Subtree::Dir,
        Ok(_) => Subtree::Absent,
        Err(e) if is_confirmed_absent(&e) => Subtree::Absent,
        Err(e) => Subtree::Unknown(format!("{} 问不出是不是目录: {e}", dir.display())),
    }
}

pub fn copy_data_tree(src_root: &Path, dst_root: &Path) -> CopySummary {
    let mut summary = CopySummary::default();

    // 先挡住"复制会出事"的指向，再动手：
    if let Err(e) = guard_destination(src_root, dst_root) {
        summary.errors.push(e);
        return summary;
    }

    for sub in ["data", "backup"] {
        let src = src_root.join(sub);
        match subtree_of(&src) {
            Subtree::Absent => continue,
            Subtree::Unknown(why) => {
                // 说得出"这一棵没搬"，调用方那句回执就不会把它念成搬完了
                summary
                    .errors
                    .push(format!("{why}；这一棵（{sub}）一个文件都没复制"));
                continue;
            }
            Subtree::Dir => {}
        }
        let dst = dst_root.join(sub);
        // 兜底，且**每个子树只判一次**：只有目标子树落进正在被复制的那棵源子树里
        // 才会自我嵌套（`dst` 本身在 `src/data` 下面，于是 `src/data` 被复制进
        // `src/data/…/data`，遍历一边读一边往里写，套娃直到撑满磁盘 —— 上一版
        // 就是这么产出 3630 个文件才被测试逮住的）。
        //
        // 刻意**不判**"目标是否落在 src_root 里面"：`data_home` 未设时 src_root 就是
        // 程序目录，而"在程序目录里新建一个子文件夹当数据目录"是完全正当的用法。
        // 上一版的宽判定把用户实测选的 `FocusFlow\123` 当成套娃拒了，而且对
        // `data`、`backup` 各报一遍，目录一个字都没换成。
        if is_same_or_under(&dst, &src) {
            summary.errors.push(format!(
                "目标落在当前 {} 子树内部（{}），已拒绝以免自我嵌套；请选一个外面的文件夹",
                sub,
                src.display()
            ));
            continue;
        }
        // 目标里源没有的旧文件（旧年度库/别名/偏好/备份或孤立 -wal/-shm）不能留在
        // 活动目录里与这次搬来的数据混在一起；先逐个改名留档，再复制源。
        archive_foreign_target_files(&src, &dst, &mut summary);
        let mut stack = vec![(src.clone(), dst.clone())];
        while let Some((s, d)) = stack.pop() {
            let entries = match std::fs::read_dir(&s) {
                Ok(it) => it,
                Err(e) => {
                    summary
                        .errors
                        .push(format!("{} 读取失败: {e}", s.display()));
                    continue;
                }
            };
            if let Err(e) = std::fs::create_dir_all(&d) {
                summary
                    .errors
                    .push(format!("{} 创建失败: {e}", d.display()));
                continue;
            }
            for entry in entries {
                let entry = match entry {
                    Ok(e) => e,
                    Err(e) => {
                        // 枚举到一半读不出来（网络盘/USB 断了会话、同步盘正握着目录）：
                        // 这一层**后面的条目一个都没被复制**。旧写法是 `entries.flatten()`，
                        // 把这条 Err 与"这里没有更多文件"折成同一个结局，而核对那一步同样
                        // 是 flatten ⇒ 两边都没看见这批文件，`verify_copy` 照样交回
                        // "每个源文件都有 counterpart"，删源那道闸就这么开着过去了。
                        // 记进 errors 之后调用方既不清标记也不删源，下次启动原地重来。
                        summary.errors.push(format!(
                            "{} 枚举到一半读不出来，这一层后面的条目没被复制: {e}",
                            s.display()
                        ));
                        continue;
                    }
                };
                let from = entry.path();
                let to = d.join(entry.file_name());
                let ft = match entry.file_type() {
                    Ok(ft) => ft,
                    Err(e) => {
                        summary
                            .errors
                            .push(format!("{} 元数据读取失败: {e}", from.display()));
                        continue;
                    }
                };
                if ft.is_dir() {
                    stack.push((from, to));
                    continue;
                }
                if !ft.is_file() {
                    // 符号链接/junction/管道：不跟随（跟上可能把复制引到目录外），但也
                    // 绝不能静默跳过 —— verify_copy 用的是同一把“跳过”的尺子，删源
                    // 那一步会把这个链接本身摘掉，回执却写“旧目录已清空”，而链接
                    // 指向的那棵子树一个字节都没有搬进新目录。
                    summary.errors.push(format!(
                        "{} 不是普通文件（可能是符号链接/junction/其它重解析点）：迁移不会跟随它，请先手工解开再重试",
                        from.display()
                    ));
                    continue;
                }
                match copy_file(&from, &to, &mut summary) {
                    Ok(()) => {}
                    Err(e) => summary
                        .errors
                        .push(format!("{} 复制失败: {e}", from.display())),
                }
            }
        }
    }

    summary
}

/// 拒绝会让这次复制失去意义的目标：同一个目录、或目标在源的 `data`/`backup` 里面。
///
/// 后者是真会发生的误操作：用户在目录选择器里顺着路径点进了当前的 `data/`，
/// 于是"把 data 复制到 data 里面"，复制出来的是一份套一份的自嵌套树。
///
/// 两侧一律用 [`stable_abs`] 规范化后再比 —— 不能一半 `canonicalize` 一半词法拼接：
/// Windows 的 `canonicalize` 会给出 `\\?\C:\...` 这种 verbatim 前缀，而用户手选的
/// 路径拼出来是 `C:\...`，`starts_with` 于是永远为假，拦截整个形同不存在。
fn guard_destination(src_root: &Path, dst_root: &Path) -> Result<(), String> {
    let src = stable_abs(src_root)
        .ok_or_else(|| format!("源目录读不出来（{}）: 路径无效", src_root.display()))?;
    let dst = stable_abs(dst_root).unwrap_or_else(|| dst_root.to_path_buf());

    if path_eq(&src, &dst) {
        return Err(format!(
            "目标就是当前的数据目录（{}），无需更改",
            src.display()
        ));
    }
    for sub in ["data", "backup"] {
        let inside = src.join(sub);
        if is_same_or_under(&dst, &inside) {
            return Err(format!(
                "目标在当前数据目录内部（{}），请选一个外面的文件夹",
                inside.display()
            ));
        }
        // 反过来：目标的那棵子树把当前这棵源子树包在里面（典型是当前数据根叫 `data`，
        // 目标选了它的上一级）。复制前的"留档目标旧文件"会把源文件当目标独有文件改名，
        // 随后复制/核对/删源一路走完，新数据根里只剩 `.pre-switch-*` 留档、程序再也认不出。
        if is_same_or_under(&inside, &dst.join(sub)) {
            return Err(format!(
                "目标（{}）会把当前数据子树（{}）包进去，迁移会改到源数据；请选一个与当前数据目录互不包含的文件夹",
                dst_root.display(),
                inside.display()
            ));
        }
    }
    // 上面的词法比较看不见 junction/符号链接：目标子树可能实际就是源子树，或者两者
    // 互相包含。那样复制阶段会把同一批文件当成“已存在”跳过，核对阶段读的也是同一份，
    // 最后删源删掉的就是唯一数据，而目标只剩一条悬空链接（例如 dst/data -> src/data）。
    // 这里把两侧都解析到真实位置再比一次。目标某些层可能还不存在：先解析最近的已存在
    // 祖先，再把剩余段拼回去；解析不出来时保留上面的词法结论，不把“看不清”当成“安全”。
    if let (Some(src_real), Some(dst_real)) =
        (resolved_for_compare(&src), resolved_for_compare(&dst))
    {
        if path_eq(&src_real, &dst_real) {
            return Err(format!(
                "目标就是当前的数据目录（{}），无需更改",
                src.display()
            ));
        }
    }
    // 两两比，不按同名配对：目标 data 指向源 backup、或目标 backup 指向源 data 同样会把
    // “留档目标旧文件/写入目标”落到源树上。任意一方包含另一方都拒绝。
    let src_subs: Vec<(&str, PathBuf)> = ["data", "backup"]
        .into_iter()
        .filter_map(|sub| resolved_for_compare(&src.join(sub)).map(|p| (sub, p)))
        .collect();
    let dst_subs: Vec<(&str, PathBuf)> = ["data", "backup"]
        .into_iter()
        .filter_map(|sub| resolved_for_compare(&dst.join(sub)).map(|p| (sub, p)))
        .collect();
    for (src_sub, src_path) in &src_subs {
        for (dst_sub, dst_path) in &dst_subs {
            if is_same_or_under(dst_path, src_path) || is_same_or_under(src_path, dst_path) {
                return Err(format!(
                    "目标目录的 {dst_sub} 与当前数据目录的 {src_sub} 实际指向同一处或互相包含（{} / {}，可能经过 junction 或符号链接），照这样复制会把源数据当成已存在跳过、删源时丢掉唯一一份；请选一个互不包含的文件夹",
                    dst.join(dst_sub).display(),
                    src.join(src_sub).display()
                ));
            }
        }
    }
    guard_target_nested_links(&dst)?;
    Ok(())
}

/// 目标子树里面也不许有符号链接/junction/其它重解析点。
///
/// 只挡子树根还不够：`dst/data/foo -> src/data/foo` 这样的嵌套链接不会被根级比较发现，
/// 复制阶段读到同一批文件会按“已存在”跳过，核对阶段读的仍是同一份，最后删源让目标
/// 只剩悬空链接。源树里的非普通条目由复制主循环拒绝；目标这一半原来只被
/// `collect_regular_files` 悄悄跳过，必须在任何写入/改名之前就拦住。
/// 子树根本身可以是用户挂到别处的 junction（提前校验里已确认它不与源树重叠）。
fn guard_target_nested_links(dst_root: &Path) -> Result<(), String> {
    for sub in ["data", "backup"] {
        let root = dst_root.join(sub);
        match subtree_of(&root) {
            Subtree::Absent => continue,
            Subtree::Unknown(why) => {
                return Err(format!(
                    "{why}：目标子树看不清，无法确认里面没有指向源数据的链接"
                ));
            }
            Subtree::Dir => {}
        }
        let mut stack = vec![root];
        while let Some(dir) = stack.pop() {
            let entries = std::fs::read_dir(&dir).map_err(|e| {
                format!(
                    "目标子树 {} 读不出来，无法确认里面没有指向源数据的链接: {e}",
                    dir.display()
                )
            })?;
            for entry in entries {
                let entry = entry
                    .map_err(|e| format!("目标子树 {} 枚举到一半读不出来: {e}", dir.display()))?;
                let path = entry.path();
                let ft = entry
                    .file_type()
                    .map_err(|e| format!("{} 的类型问不出: {e}", path.display()))?;
                if ft.is_dir() {
                    stack.push(path);
                    continue;
                }
                if ft.is_file() {
                    continue;
                }
                return Err(format!(
                    "目标目录里有符号链接/junction/其它重解析点（{}）：迁移不跟随目标里的链接，因为它可能正指向源数据，复制/核对会把同一份文件当成已存在、删源后只剩悬空链接；请先手工解开再重试",
                    path.display()
                ));
            }
        }
    }
    Ok(())
}

/// 解析成便于比较的真实路径（会解析 junction/符号链接）。
///
/// `std::fs::canonicalize` 对尚不存在的路径会失败，而目标在“更改数据目录”的提前校验
/// 阶段本来就可能还没建。因此只解析最近一个确实存在的祖先，再把尾段按原样拼回去。
/// 连祖先都解析不了（空路径、权限挡住、循环链接等）就交回 `None`，调用方继续用
/// 词法比较的结论，不把这一次解析失败误当成“不在源里”。
fn resolved_for_compare(p: &Path) -> Option<PathBuf> {
    let abs = stable_abs(p)?;
    let mut tail: Vec<std::ffi::OsString> = Vec::new();
    let mut cur: &Path = &abs;
    loop {
        if let Ok(real) = std::fs::canonicalize(cur) {
            let mut out = real;
            for part in tail.iter().rev() {
                out.push(part);
            }
            return Some(out);
        }
        tail.push(cur.file_name()?.to_os_string());
        cur = cur.parent()?;
    }
}

/// 绝对化 + 词法折叠 `.`/`..`，**不碰文件系统**。
///
/// 刻意不用 `std::fs::canonicalize`：① 目标目录常常还不存在（新建目录是正常用法），
/// canonicalize 那种情况直接失败；② 它在 Windows 上返回 `\\?\` verbatim 形式，
/// 与用户手选路径的拼法不同形，前缀比较会静默判假（就是上面那段注释说的漏拦截）。
/// 代价是看不清符号链接/junction 的真身 —— 目录选择器给的是真路径，这个代价可以接受。
fn stable_abs(p: &Path) -> Option<PathBuf> {
    match std::path::absolute(p) {
        Ok(abs) => Some(abs),
        // 空串之类的输入 absolute 会 Err；退化成词法折叠，实在也没内容可比就算了。
        Err(_) => (!p.as_os_str().is_empty()).then(|| p.to_path_buf()),
    }
}

/// 单文件复制：同大小且同内容才跳过；否则先把目标改名留档，再整份写过来。
fn copy_file(from: &Path, to: &Path, summary: &mut CopySummary) -> anyhow::Result<()> {
    use crate::db::connection::Presence;
    // 目标那一格要答三件事，`to.exists()` 只答得了两件：确认没有、读得动，以及**这一刻问不出**
    // （那份正被别的程序握着、杀软首扫、移动盘刚休眠）。第三件被读成「没有」时，下面整段保护
    // （同文件判据、内容比对、`keep_aside` 留档）一起被跳过，直奔最后那句 `fs::copy`
    // **截断覆盖**目标上那份唯一副本 —— 而换完目录随后还要删源，好数据两头都没了。
    // `keep_aside` 自己认得"读不出就不覆盖"（它上面的注释写的就是这条），却被这一问绕了过去：
    // 尺子要用在同一层上，而不是只在里面那一层。
    let target = probe_open(to);
    if let Presence::Unreadable(reason) = &target {
        summary.errors.push(format!(
            "说不出 {} 在不在（{reason}）—— 这一次不覆盖它：先让那个名字读得出来再改目录",
            to.display()
        ));
        return Ok(());
    }
    if matches!(target, Presence::Yes) {
        if same_file(from, to) {
            summary
                .skipped_existing
                .push(format!("{}（源与目标是同一个文件）", from.display()));
            return Ok(());
        }
        // 只比大小不比 mtime：复制会把 mtime 带过去，重复点一次"更改"之后两边
        // 再核一遍内容：SQLite 文件按页分配，两份**内容不同**的库撞出同一个字节数是
        // 常事（没写过几行的库尤其如此）。只比大小的话这种巧合会被判成"已经搬过了"
        // 而跳过，随后删源那一步照样通过 —— 用户的历史就此没了，新目录里躺着的是
        // 别人的那份。
        let same_len = std::fs::metadata(from)
            .and_then(|a| std::fs::metadata(to).map(|b| (a, b)))
            .map(|(a, b)| a.len() == b.len())
            .unwrap_or(false);
        if same_len && contents_equal(from, to) {
            summary.skipped_existing.push(from.display().to_string());
            return Ok(());
        }
        match keep_aside(to) {
            Ok(Some(kept)) => summary.backed_up.push(kept.display().to_string()),
            Ok(None) => {}
            Err(e) => {
                // 留不住就不覆盖：目标那份是唯一副本，宁可这次不搬、报错误让用户处理，
                // 也不能拿它赌一把（同 migration::import_legacy_data 的取舍）。
                summary
                    .errors
                    .push(format!("{} 覆盖前留档失败，已跳过: {e}", to.display()));
                return Ok(());
            }
        }
    }
    if let Some(parent) = to.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let len = std::fs::metadata(from).map(|m| m.len()).unwrap_or(0);
    std::fs::copy(from, to)?;
    summary.copied += 1;
    summary.bytes += len;
    Ok(())
}

/// 把目标子树里「源树没有对应普通文件」的旧文件改名到 `.pre-switch-*` 留档。
///
/// 迁移成功后会删源，目标里若还留着旧安装独有的年度库、配置、备份或 orphan
/// `-wal/-shm`，它们就会混进新数据根（SQLite 打开主库时还可能吃进旧边车）。
/// 源里也有的同名文件交给 [`copy_file`]：同内容重试会跳过，不重复留档；
/// 已经叫 `.pre-switch-*` 的归档文件是上一次的留档，重试时不再二次改它。
fn archive_foreign_target_files(src_tree: &Path, dst_tree: &Path, summary: &mut CopySummary) {
    if !matches!(subtree_of(dst_tree), Subtree::Dir) {
        return;
    }
    let source_files = match collect_regular_files(src_tree) {
        Ok(files) => files,
        // 源树读不出来由复制主循环报错并保住源；这里不先动目标。
        Err(_) => return,
    };
    let target_files = match collect_regular_files(dst_tree) {
        Ok(files) => files,
        Err(e) => {
            summary.errors.push(format!(
                "目标旧内容（{}）读不出来，无法确认不会混入旧数据: {e}",
                dst_tree.display()
            ));
            return;
        }
    };
    for rel in target_files {
        if rel
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.contains(".pre-switch-"))
        {
            continue;
        }
        if source_files.contains(&rel) {
            continue;
        }
        let path = dst_tree.join(&rel);
        match keep_aside(&path) {
            Ok(Some(kept)) => summary.backed_up.push(kept.display().to_string()),
            Ok(None) => {}
            Err(e) => summary.errors.push(format!(
                "{} 是目标里源没有的旧文件，但没能留档移开: {e}",
                path.display()
            )),
        }
    }
}

/// 递归列出子树里的普通文件（相对 `root` 的路径）。枚举到任何错误都整次失败。
fn collect_regular_files(root: &Path) -> std::io::Result<std::collections::HashSet<PathBuf>> {
    let mut out = std::collections::HashSet::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir)? {
            let entry = entry?;
            let path = entry.path();
            let ft = entry.file_type()?;
            if ft.is_dir() {
                stack.push(path);
            } else if ft.is_file() {
                if let Ok(rel) = path.strip_prefix(root) {
                    out.insert(rel.to_path_buf());
                }
            }
        }
    }
    Ok(out)
}

fn restore_kept_sidecars(dst: &Path, kept: &Path, moved: &[&str]) -> Vec<String> {
    let mut leftover = Vec::new();
    for suffix in moved.iter().rev() {
        let from = with_suffix(kept, suffix);
        let to = with_suffix(dst, suffix);
        if let Err(e) = std::fs::rename(&from, &to) {
            leftover.push(format!("{} 搬不回 {}（{e}）", from.display(), to.display()));
        }
    }
    leftover
}

/// 把目标上原有的文件改名成 `<原名>.pre-switch-<时间戳>`；**确认**不存在时才是 No-op。
///
/// 用 rename 而不是 copy：省一次全量读写，也不会出现"复制到一半失败、原文件与
/// 副本都不完整"的中间态。
///
/// 附属文件**先**搬、主库**后**搬，搬不动就整次失败（这条顺序与
/// `migration::backup_before_overwrite` 现在一致 —— 那边原先也是先搬主库、再 `let _ =`
/// 吞掉附属的失败，被现量之后改了过来，这里当时漏下了）。反过来的话失败那一刻目录里躺着的是
/// 「主库已改名带走、它那份 `-wal` 还在原位」的半套状态，而调用方只看到一句错误文案，
/// 不知道目录被动过；下一次重试时目标名已经空了 ⇒ 直接用源副本**盖上那份没搬走的旧
/// `-wal`**，SQLite 打开它时照这份错配的 WAL 恢复，而搬运随后还要删源 —— 唯一一份好数据
/// 就在那个被删的源目录里。
///
/// 「读不出它在不在」也不许当「不在」：这一步之后就是截断覆盖（`fs::copy`），
/// 说不准时宁可这次不搬。
fn keep_aside(dst: &Path) -> anyhow::Result<Option<PathBuf>> {
    match dst.metadata() {
        Ok(_) => {}
        Err(e) if is_confirmed_absent(&e) => return Ok(None),
        Err(e) => {
            return Err(anyhow::anyhow!(
                "读不出 {} 在不在（{e}）：说不准就不覆盖它",
                dst.display()
            ))
        }
    }
    let timestamp = chrono::Local::now().format("%Y%m%d_%H%M%S%3f").to_string();
    let mut name = dst
        .file_name()
        .map(|s| s.to_os_string())
        .unwrap_or_default();
    name.push(format!(".pre-switch-{timestamp}"));
    let kept = dst.with_file_name(name);
    // WAL 附属文件必须跟着主库走：只搬主库，目标目录里那份 `-wal` 就留在原位配上了新主库。
    // 附属文件本就不存在是常态（多数库早就 checkpoint 了），所以只在存在时搬；
    // 搬不动就当失败：宁可这次不覆盖，也不能留下主库与 wal 成套但来源不同的两份。
    let mut moved: Vec<&str> = Vec::new();
    for suffix in ["-wal", "-shm"] {
        let sidecar = with_suffix(dst, suffix);
        match sidecar.metadata() {
            Ok(_) => {
                if let Err(e) = std::fs::rename(&sidecar, with_suffix(&kept, suffix)) {
                    let leftover = restore_kept_sidecars(dst, &kept, &moved);
                    anyhow::bail!(
                        "{} 没能一起留档（{e}）；已搬边车已恢复{}",
                        sidecar.display(),
                        if leftover.is_empty() {
                            String::new()
                        } else {
                            format!("，但仍有残留：{}", leftover.join("；"))
                        }
                    );
                }
                moved.push(suffix);
            }
            Err(e) if is_confirmed_absent(&e) => {}
            Err(e) => {
                let leftover = restore_kept_sidecars(dst, &kept, &moved);
                anyhow::bail!(
                    "读不出 {} 在不在（{e}）；已搬边车已恢复{}",
                    sidecar.display(),
                    if leftover.is_empty() {
                        String::new()
                    } else {
                        format!("，但仍有残留：{}", leftover.join("；"))
                    }
                );
            }
        }
    }
    if let Err(e) = std::fs::rename(dst, &kept) {
        let leftover = restore_kept_sidecars(dst, &kept, &moved);
        anyhow::bail!(
            "{} 没能留档（{e}）；已搬边车已恢复{}",
            dst.display(),
            if leftover.is_empty() {
                String::new()
            } else {
                format!("，但仍有残留：{}", leftover.join("；"))
            }
        );
    }
    Ok(Some(kept))
}

/// `metadata()` 报回来的错里，只有「确实没有这个东西」才算 No-op。
///
/// `Path::exists()` / `is_dir()` 把「查不动」（移动盘刚唤醒、杀软首扫、同步盘占位、
/// 只读句柄挡着）折成「没有」，而这一步之后是**截断覆盖**。口径与本仓库 `Presence`
/// 那一条一致（旧桌面端那个 `FileState` 是同一形状，那份随前端一起删了）：三种结局分开。
///
/// `pub(crate)` 之后本 crate 里问"在不在"的地方都共用这一句判据
/// （`db::queries::classify_stat`、`edge_history::remove_temp_copy` 与
/// `edge_history::get_edge_history_counts`）—— 这条规则原先在三个文件里各写了一遍。
pub(crate) fn is_confirmed_absent(err: &std::io::Error) -> bool {
    err.kind() == std::io::ErrorKind::NotFound
}

/// 「这个东西在不在」——**真开一次只读句柄**来问，交回三种结局。
///
/// 用在"问完这一步就要覆盖或搬走那个文件"的地方。`Path::exists()` 与 `metadata()` 问的
/// 都是"能不能取到属性"，而那一刻要防的是「文件在、却问不出」（别的程序正握着句柄、杀软
/// 首扫、移动盘刚唤醒）：`exists()` 把它读成"没有"，调用方就当场覆盖那份还在被用的库，
/// 连留档都不留。开一次句柄分得清三件事 —— 开得上＝在，`NotFound`＝确认没有，其余＝说不出。
/// 口径与 [`is_confirmed_absent`] 一致：只有 `NotFound` 算"确认没有"。
///
/// `pub(crate)`：导入链（`migration::backup_before_overwrite`、`import_year_db`）与备份
/// 侧（`db::maintenance` 的清扫、体量探针）原先各写一遍"在不在"，现在共用这一把尺子。
///
/// 开不上时先看一眼是不是**目录占着这个名字**（导入时被同步盘挪过、或被换成同名目录的现场）：
/// 那是"有东西挡着"的确证而不是"问不出"，按 `Yes` 交回 —— 让调用方走到它自己那一步的
/// "这个库打不开"分支去说清细节，别在这一问就被折成"说不出在不在"。
pub(crate) fn probe_open(path: &Path) -> crate::db::connection::Presence {
    use crate::db::connection::Presence;
    match std::fs::File::open(path) {
        Ok(_) => Presence::Yes,
        Err(e) if is_confirmed_absent(&e) => Presence::No,
        Err(_) if path.is_dir() => Presence::Yes,
        Err(e) => Presence::Unreadable(format!("{}: {e}", path.display())),
    }
}

/// 在文件名的**末尾**接一段后缀（`focusflow_2026.db` → `focusflow_2026.db-wal`）。
///
/// 走 `OsString` 而不是 `format!("{}", path.display())`：后者对非 UTF-8 文件名是 lossy
/// 转换，拼出来的路径根本不存在 —— 本仓库的复制链在别处也刻意保 `OsString` 原名。
/// `migration::backup_before_overwrite` 共用这一份（那条链原先正是用 lossy 拼接的）。
pub(crate) fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path
        .file_name()
        .map(|s| s.to_os_string())
        .unwrap_or_default();
    name.push(suffix);
    path.with_file_name(name)
}

/// Windows 上路径比较不区分大小写（`C:\data` 与 `c:\DATA` 是同一个目录），其他平台按原样。
///
/// 逐段比而不是比字符串：`data2` 不能因为字面前缀像 `data` 就被当成它的子目录。
fn is_same_or_under(path: &Path, base: &Path) -> bool {
    if !cfg!(windows) {
        return path.starts_with(base);
    }
    let mut p = path.components();
    for b in base.components() {
        match p.next() {
            Some(c)
                if c.as_os_str().to_string_lossy().to_lowercase()
                    == b.as_os_str().to_string_lossy().to_lowercase() => {}
            _ => return false,
        }
    }
    true
}

fn path_eq(path: &Path, other: &Path) -> bool {
    is_same_or_under(path, other) && is_same_or_under(other, path)
}

/// 两个路径是不是同一个目录？`PathBuf` 的相等是按字节比的，Windows 上同一个目录
/// 至少有下列写法：`C:\data`、`C:\data\`、`C:/data`、`c:\DATA`。
///
/// 先按段折大小写比一次（目标常常还不存在，`canonicalize` 会失败）；字节不等且两边
/// 都读得出来时才 `canonicalize`（它还会解析短名/junction）。
fn same_directory(a: &Path, b: &Path) -> bool {
    if path_eq(a, b) {
        return true;
    }
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(x), Ok(y)) => x == y,
        _ => false,
    }
}

/// 搬运结果（供日志与启动报告措辞用）。
#[derive(Debug)]
pub struct MigrationReport {
    /// 旧数据根
    pub from: PathBuf,
    /// 新数据根
    pub to: PathBuf,
    /// 复制汇总
    pub summary: CopySummary,
    /// 没删干净的源侧条目数（删除失败不影响"数据已在新目录"这一事实，只说明要手工清）
    pub leftover_in_source: usize,
}

impl MigrationReport {
    /// 启动日志/状态行那一句：搬了多少、旧目录清没清、目标里原有的文件被留档到哪儿。
    ///
    /// `backed_up` 以前只写进结构体、没人读：目标目录里原有的同名文件被改名成
    /// `.pre-switch-*` 之后，屏上和日志里一个字都没有，用户会以为那份历史没了。
    pub fn summary_line(&self) -> String {
        let mut line = format!(
            "数据目录已搬运：{} → {}（{} 个文件 / {} 字节，{}）",
            self.from.display(),
            self.to.display(),
            self.summary.copied,
            self.summary.bytes,
            if self.leftover_in_source > 0 {
                format!(
                    "旧目录还剩 {} 项删不掉，可手工清理",
                    self.leftover_in_source
                )
            } else {
                "旧目录已清空".to_string()
            }
        );
        if !self.summary.backed_up.is_empty() {
            line.push_str(&format!(
                "；目标目录原有的 {} 份文件已改名留档：{}",
                self.summary.backed_up.len(),
                self.summary.backed_up.join("、")
            ));
        }
        line
    }
}

/// 留给启动报告的一条说明：只有失败才填（全绿不该打扰用户，这是 B15 的既有口径）。
static STARTUP_NOTICE: Mutex<Option<crate::startup::CheckResult>> = Mutex::new(None);

/// 取走启动报告要并入的那条说明（取后即空，保证只报一次）。
pub fn take_startup_notice() -> Option<crate::startup::CheckResult> {
    STARTUP_NOTICE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .take()
}

/// 配置里那两行 + 本进程实际生效的数据根 → 这次启动该做什么。**纯判断，不做任何副作用**。
///
/// 抽出来是因为 `run_pending_migration` 读的是 `config::instance()`，而那个单例一个进程
/// 只能初始化一次、路径启动即钉死（见 `migrate_data_tree` 的注释），单测里换不了目录；
/// 判断本身却是最容易判错、也最需要反例的一环。
#[derive(Debug)]
enum MigrationPlan {
    /// 标记与生效的数据根确实是同一个目录，而配置里的 `data_home` 也就是这个目录 ——
    /// 那是"先写标记、再写新目录"中途落盘失败留下的半写状态（`desktop` 侧
    /// `change_data_dir` 的注释里写明了这个顺序是故意的）：没有可搬的东西，清掉标记即可。
    ClearMarker,
    /// 配置里的新数据目录**没有生效**（`paths::resolve_data_home` 在目标建不出来时会
    /// 回落到程序目录：USB/网络盘开机还没就绪、同名普通文件、权限不足都是这一类）。
    /// 此刻指向的不是用户选的那个地方，而这次搬运是不可逆的（删源 + 清标记）⇒ 什么都不做，
    /// 标记留着下次重试。
    RetryLater {
        configured: PathBuf,
        problem: String,
    },
    /// 正常搬运。
    Migrate { from: PathBuf, to: PathBuf },
}

/// 把配置里的 `data_home` 原文按 `paths::resolve_data_home` 的同一条规则展开
/// （绝对路径原样、相对路径以程序目录为基准，盘符相对/根相对也由同一把尺子补齐），
/// 好让两边比的是同一种东西。公式只有 [`paths::expand_configured_dir`] 那一份。
fn expand_data_home(configured: &str, app_dir: &Path) -> PathBuf {
    paths::expand_configured_dir(configured, app_dir)
}

fn plan_migration(
    from_raw: &str,
    configured_raw: &str,
    app_dir: &Path,
    resolved: &Path,
) -> MigrationPlan {
    let from = PathBuf::from(from_raw);
    // 这道闸必须在 `from == resolved` 之前：目标没生效时 `resolved` 就是程序目录，
    // 而旧目录在很多情形里也正是程序目录 —— 两者撞成同一个，下面的半写分支就会
    // 抢在"目标没到"这一支前面命中，把标记清掉。清掉等于把"这次没搬成"变成
    // "永远不再搬"（与 `migrate_data_tree` 为"旧根读不出来"补的那道闸是同一族，
    // 那处防的是源侧，这里防的是目标侧）。
    let configured_raw = configured_raw.trim();
    if !configured_raw.is_empty() {
        let configured = expand_data_home(configured_raw, app_dir);
        if !same_directory(&configured, resolved) {
            return MigrationPlan::RetryLater {
                problem: format!(
                    "配置里的新数据目录（{}）这次没能生效，本进程实际指向 {}；\
                     多半是那个盘还没就绪或建不出来。搬运是不可逆的（核对通过就删源），\
                     不能做在没到达的目标上 —— 标记保留，下次启动重试",
                    configured.display(),
                    resolved.display()
                ),
                configured,
            };
        }
    }
    if same_directory(&from, resolved) {
        return MigrationPlan::ClearMarker;
    }
    MigrationPlan::Migrate {
        from,
        to: resolved.to_path_buf(),
    }
}

/// 启动早期调用：配置里留着 `[paths] data_migrate_from` 就把旧数据根的 `data/`+`backup/`
/// 搬进新数据根，逐文件核对无误后删掉源侧，再清掉标记。没有标记时零成本返回。
///
/// 为什么搬运动作在**新进程**而不是点「更改数据文件夹」的那个进程：本进程从解析出数据
/// 目录那一刻起就一直按它写（写线程、备份/采样/统计线程都是常驻的），当场把目录搬走
/// 之后到进程真退出之间还会往旧目录落增量 —— 新目录里没有那一份，表现就是"搬完还差一截"，
/// 也正是他说的"两份数据差得越来越远"。让旧进程把自己那套写完整、备份完整再死，
/// 新进程搬走的就是完整结果。
///
/// 每一步都可重放：复制/校验没过 → 源侧一个字不动、标记留着（下次启动重试），并把本进程
/// 的数据根**钉回旧目录**继续记录（失败不能让按键白打）；复制成功但删源失败 → 数据已在
/// 新目录、标记已清，只留一条"旧目录请手工清理"的说明。
pub fn run_pending_migration() -> Option<MigrationReport> {
    let cfg = crate::config::instance();
    let from_raw = cfg.get("paths", "data_migrate_from").trim().to_string();
    if from_raw.is_empty() {
        return None;
    }
    let configured_raw = cfg.get("paths", "data_home").trim().to_string();
    let resolved = paths::data_home();
    let from = PathBuf::from(&from_raw);
    match plan_migration(&from_raw, &configured_raw, &paths::app_dir(), &resolved) {
        MigrationPlan::RetryLater {
            configured,
            problem,
        } => {
            // 与"搬不成"同一套处置：钉回旧目录继续记录、标记留着、启动报告出声。
            give_up(&from, &configured, problem);
            None
        }
        MigrationPlan::ClearMarker => {
            tracing::warn!(
                "data_migrate_from 与 data_home 是同一个目录（{}），没有可搬的东西，清掉标记",
                from.display()
            );
            clear_marker(cfg);
            None
        }
        MigrationPlan::Migrate { from, to } => match migrate_data_tree(&from, &to) {
            Ok(report) => {
                clear_marker(cfg);
                tracing::info!("{}", report.summary_line());
                Some(report)
            }
            Err(problem) => {
                give_up(&from, &to, problem);
                None
            }
        },
    }
}

/// 搬家本身：复制 → 逐文件核对 → 删源。任何一步没过就返回 Err，**源侧一个字不动**
/// （目标里可能已经躺着一半，这没关系：标记留着，下次启动重放，同大小的文件会被跳过）。
///
/// 刻意与 [`run_pending_migration`] 分开：那边要读/清 config 的进程级单例，而它一个
/// 进程只能初始化一次、路径启动即钉死，单测里换不了目录；不依赖配置的部分拆出来才按得住。
/// 成功后由调用方清标记。
pub fn migrate_data_tree(from: &Path, to: &Path) -> Result<MigrationReport, String> {
    // 源侧根目录必须读得出来。旧写法让"旧根里既没有 data/ 也没有 backup/"一路
    // continue 过去：copy_data_tree 零错误、verify_copy 零核对项、remove_source_trees
    // 零可删 → 返回 Ok(copied: 0) → 调用方清掉 data_migrate_from 标记。可"旧数据根
    // 此刻读不出来"（U 盘/网络盘还没挂上、`data_home` 回退成了程序目录、config.ini
    // 里那行是相对路径而 CWD 变了）与"旧根确实没有历史"在旧实现里长得一模一样，
    // 前者被清掉标记就等于从"这次没搬成"升级成"永远不再搬"：全部历史留在旧目录，
    // 新目录从今天起开始攒第二份，两边越差越远。
    if !from.is_dir() {
        return Err(format!(
            "旧数据目录读不出来（{}）：不存在、不是目录，或那个盘还没挂上；标记保留，下次启动重试",
            from.display()
        ));
    }
    // 复用连接池要先放干净：这一路最后一步是**删源侧**（`remove_source_trees`），
    // 而 Windows 上句柄还握着的文件删不掉 —— 删不掉的后果不是留点垃圾，是
    // "两棵都还在、从今天起各攒一份历史"。备份那一路同理，见 `backup_database`。
    crate::db::connection::clear_aux_cache();
    // 读得出来、但两棵子树都没有：这确实是"没有可搬的历史"，让它成功（否则刚装完
    // 就改目录的用户会被这个标记钉在旧目录上，永远搬不完），只留一条 warn 备查。
    if !from.join("data").is_dir() && !from.join("backup").is_dir() {
        tracing::warn!(
            "旧数据目录 {} 里没有 data/ 也没有 backup/，本次按「没有可搬的历史」完成",
            from.display()
        );
    }
    // 同一个目录的两种写法必须在这里再拦一次。`run_pending_migration` 那道
    // `from == to` 是 `PathBuf` 的字节比较，而 Windows 上 `C:\data`、`C:\data\`、
    // `c:/DATA` 指的是同一个目录：闸过了以后下面的 `copy_data_tree` 是自己抄自己、
    // `verify_copy` 天然全对，最后 `remove_source_trees(from)` 删掉的正是**活目录**。
    if same_directory(from, to) {
        tracing::warn!(
            "新旧数据目录其实是同一个（{}），没有可搬的东西；源侧一个文件都不动",
            from.display()
        );
        return Ok(MigrationReport {
            from: from.to_path_buf(),
            to: to.to_path_buf(),
            summary: CopySummary::default(),
            leftover_in_source: 0,
        });
    }
    let summary = copy_data_tree(from, to);
    if summary.has_errors() {
        return Err(join_errors(&summary));
    }
    // 只数 copied 不够：`backup` 在旧目录本来就不存在时 copied 天然是 0，
    // 而这里要的是"源侧每一个文件都在新目录里有一份同大小的对应物"。
    verify_copy(from, to)?;
    let leftover_in_source = remove_source_trees(from);
    Ok(MigrationReport {
        from: from.to_path_buf(),
        to: to.to_path_buf(),
        summary,
        leftover_in_source,
    })
}

/// 搬不成：把本次运行的数据根钉回旧目录，并给启动报告一条失败说明。
///
/// 这里刻意**不碰配置**：`data_migrate_from` 保持原样就是"下次启动重试"的全部内容，
/// 而 `data_home` 也已经写好了 —— 失败只是本次退回旧目录继续记录，不代表放弃新目录。
fn give_up(from: &Path, to: &Path, problem: String) {
    tracing::error!(
        "数据目录迁移失败（{} → {}）：{problem}；本次继续用旧目录，标记已保留，下次启动会重试",
        from.display(),
        to.display()
    );
    // 先钉住再报：数据必须有个能写的地方，而新目录此刻可能是半空的 —— 按它记录等于
    // 把新键鼠写进一个不完整的历史里。
    paths::force_data_home(from);
    *STARTUP_NOTICE.lock().unwrap_or_else(|e| e.into_inner()) =
        Some(crate::startup::CheckResult::fail(
            "数据目录迁移",
            format!(
                "没能搬到 {}（{}）；本次仍记在旧目录 {}，标记留着下次重试。原因：{problem}",
                to.display(),
                from.display(),
                from.display()
            ),
        ));
}

/// 清掉待搬运标记并立刻落盘（去抖那一路来不及：进程可能马上就退了）。
///
/// 走 `set_now` 而不是 `set` + 另一次 `save`：`set` 恒回 `Ok(())`，所以从前那句
/// 「清除 data_migrate_from 失败」和它后面的 `return` 是一条死路，写没落成只有
/// `save` 那一问知道。现在一问就知道，而失败照旧只记日志、不清内存里那份标记的
/// 运行时值 —— 文件里留着，下一次启动会再搬一次再清一次。
fn clear_marker(cfg: &crate::config::FocusFlowConfig) {
    if let Err(e) = cfg.set_now("paths", "data_migrate_from", "") {
        tracing::error!("清除 data_migrate_from 没落盘: {e}（标记留在文件里，下次启动会重试）");
    }
}

fn join_errors(summary: &CopySummary) -> String {
    summary.errors.join("；")
}

/// 源侧每一个文件都得在新目录里有同大小的一份，否则不许删源。
fn verify_copy(src_root: &Path, dst_root: &Path) -> Result<(), String> {
    for sub in ["data", "backup"] {
        let base = src_root.join(sub);
        match subtree_of(&base) {
            // 确认没有这一棵：没什么要核对的
            Subtree::Absent => continue,
            // 问不出：这一棵里的文件一个都没核对过，删源这道闸不许开
            Subtree::Unknown(why) => {
                return Err(format!("{why}：这一棵（{sub}）没能核对，不敢删源"));
            }
            Subtree::Dir => {}
        }
        let mut stack = vec![base.clone()];
        while let Some(dir) = stack.pop() {
            let entries = std::fs::read_dir(&dir)
                .map_err(|e| format!("{} 读取失败，无法核对: {e}", dir.display()))?;
            for entry in entries {
                let entry = match entry {
                    Ok(e) => e,
                    // 这一问的关键不对称：核对阶段"看不见某一条"绝不等于"那条不存在"。
                    // 旧写法 `entries.flatten()` 加 `let Ok(ft) = … else { continue }`
                    // 把两种"问不出"都当成"这一条不用核对"，于是复制阶段没搬走的文件
                    // 在核对阶段也一起消失，`Ok(())` 交出去、旧目录被删 —— 与本模块头
                    // 那句"删源只发生在复制成功且逐文件核对通过之后"正好相反。
                    Err(e) => {
                        return Err(format!(
                            "{} 枚举到一半读不出来（{e}）：这一层没能核对完，不敢删源",
                            dir.display()
                        ));
                    }
                };
                let from = entry.path();
                let ft = match entry.file_type() {
                    Ok(ft) => ft,
                    Err(e) => {
                        return Err(format!(
                            "{} 的类型问不出（{e}）：这一条没能核对，不敢删源",
                            from.display()
                        ));
                    }
                };
                if ft.is_dir() {
                    stack.push(from);
                    continue;
                }
                if !ft.is_file() {
                    continue;
                }
                // 相对路径必须相对**这棵子树的根**（`src_root/data`）来算，再挂到
                // `dst_root/data` 上。相对 `src_root` 算出来的相对段本身已经含 `data/`，
                // 拼下去就是 `新目录/data/data/xxx.db` —— 核对永远找不到文件，
                // 于是永远不敢删源、永远退回旧目录、下次启动原地重来（上一版就是这么
                // 被单测当场抓住的）。
                let rel = from.strip_prefix(&base).unwrap_or(Path::new(""));
                let to = dst_root.join(sub).join(rel);
                let want = std::fs::metadata(&from)
                    .map(|m| m.len())
                    .unwrap_or(u64::MAX);
                match std::fs::metadata(&to) {
                    Ok(m) if m.len() == want => {
                        // 核对必须是内容级的：这道闸是"能不能删旧目录"的唯一依据，
                        // 而复制那一步对同大小的文件是允许跳过的 —— 两边都用大小
                        // 当判据，等于同一条弱判据把两道关，跳过的错误就没人兜底了。
                        if !contents_equal(&from, &to) {
                            return Err(format!(
                                "{} 在新目录里大小相同但内容不同（{}），不敢删源",
                                from.display(),
                                to.display()
                            ));
                        }
                    }
                    Ok(m) => {
                        return Err(format!(
                            "{} 在新目录里大小对不上（{} vs {}），不敢删源",
                            from.display(),
                            m.len(),
                            want
                        ))
                    }
                    Err(e) => {
                        return Err(format!(
                            "{} 在新目录里不存在（{}）: {e}，不敢删源",
                            from.display(),
                            to.display()
                        ))
                    }
                }
            }
        }
    }
    Ok(())
}

/// 删掉旧数据根的 `data/`、`backup/` 两棵子树，返回没删掉的顶层条目数。
///
/// 只删这两棵，绝不整个删掉 `from`：默认情形下 `from` 就是程序目录，那里还放着
/// config.ini、日志与插件，它们跟着程序走、不归这次搬运管。
/// 删源时问到的四种结局。只有 `Absent`（`NotFound`）能当成"本来就没有"；
/// 受限、被握着、路径形状不对都是 `Unknown`，回执必须承认"没敢删/没删成"。
#[derive(Debug, PartialEq, Eq)]
enum EntryState {
    Absent,
    NotDir,
    Dir,
    Unknown,
}

fn entry_state(meta: &std::io::Result<std::fs::Metadata>) -> EntryState {
    match meta {
        Err(e) if is_confirmed_absent(e) => EntryState::Absent,
        Err(_) => EntryState::Unknown,
        Ok(m) if m.is_dir() => EntryState::Dir,
        Ok(_) => EntryState::NotDir,
    }
}

fn remove_source_trees(from: &Path) -> usize {
    let mut leftover = 0;
    for sub in ["data", "backup"] {
        let dir = from.join(sub);
        // 与复制/核对两处同一把三态尺子：`!dir.exists()` 会把"这一刻问不出"（盘休眠、
        // ACL、换成同名文件）折成"没有"，回执就会说旧目录已经清干净，而它整棵还在。
        let meta = std::fs::metadata(&dir);
        match entry_state(&meta) {
            EntryState::Absent => continue,
            EntryState::Unknown => {
                if let Err(e) = &meta {
                    tracing::warn!("旧目录 {} 这一刻问不出，本次不删: {e}", dir.display());
                }
                leftover += 1;
                continue;
            }
            EntryState::NotDir => {
                // 同名普通文件：不是可删的子树，也不该误删 —— 照旧记一条没清掉的账。
                leftover += 1;
                continue;
            }
            EntryState::Dir => {}
        }
        if let Err(e) = std::fs::remove_dir_all(&dir) {
            tracing::warn!("旧目录 {} 没能删除: {e}", dir.display());
            leftover += std::fs::read_dir(&dir).map(|it| it.count()).unwrap_or(1);
        }
    }
    leftover
}

/// 两个路径是否指向同一个文件（照 `migration::same_file` 的口径：认不出来就当不是）。
fn same_file(a: &Path, b: &Path) -> bool {
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(x), Ok(y)) => x == y,
        _ => false,
    }
}

/// 分块比对用的缓冲区大小。刻意小：这条链跑在主线程启动路径上，
/// 两个栈上缓冲加起来只有 64KB。
const CONTENT_CHUNK: usize = 32 * 1024;

/// 读到缓冲满或 EOF，返回实际读到的字节数（EOF 时可能少于一整块）。
fn fill(r: &mut impl std::io::Read, buf: &mut [u8]) -> std::io::Result<usize> {
    let mut done = 0;
    while done < buf.len() {
        match r.read(&mut buf[done..]) {
            Ok(0) => break,
            Ok(n) => done += n,
            Err(ref e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(done)
}

/// 两个文件内容是否逐字节相同；任一读不开都当"不同"（宁可多搬一次，不许误判成相同）。
///
/// 这是"跳过"与"删源"两处判据的最后一道闸，所以比对而不是哈希：哈希要在两份文件
/// 都读完之后才能比，而内容在第 1 个块就不一样的常见情形下，比对可以立刻收工。
fn contents_equal(a: &Path, b: &Path) -> bool {
    let Ok(mut fa) = std::fs::File::open(a) else {
        return false;
    };
    let Ok(mut fb) = std::fs::File::open(b) else {
        return false;
    };
    let mut ba = [0u8; CONTENT_CHUNK];
    let mut bb = [0u8; CONTENT_CHUNK];
    loop {
        let ra = fill(&mut fa, &mut ba);
        let rb = fill(&mut fb, &mut bb);
        match (ra, rb) {
            (Ok(0), Ok(0)) => return true,
            (Ok(x), Ok(y)) if x == y && ba[..x] == bb[..y] => {}
            _ => return false,
        }
    }
}
#[cfg(test)]
mod tests;

#[cfg(test)]
mod migration_plan_tests;

#[cfg(test)]
mod delete_gate_tests;
