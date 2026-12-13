-- FocusFlow 插件：记账本（对标 Python 版）
-- 收支记录增删改查、分类/子分类筛选、日期范围、关键词搜索、分页、
-- 月度汇总（含分类明细）、分类/细分盈亏（可带日期范围、页面表格）、距今多久、
-- 常用模板一键记账
-- 依赖宿主 API：focusflow.accounting_*

PLUGIN_NAME = "记账本"
PLUGIN_DESC = "收支记录管理：增删改查、类型/分类/日期筛选与排序、快速记账、常用模板、统计子页（月度概览/近12月趋势/分类排行）、月度汇总翻月与环比、盈亏表（分类/细分，可选时间范围）"
PLUGIN_VERSION = "1.4.0"
PLUGIN_AUTHOR = "FocusFlow"

-- 自刷节奏：这一页每次重算要问三趟库，是五本里最重的一页（实测每次约 17 ms）。
-- 按 5 秒一档：数据最多晚 5 秒，而每秒往主线程挖一次 17 ms 的坑是看得见的卡顿。
-- 记完一笔账要立刻看到新行 —— 那一步走的是「动作之后马上刷」，与这一条无关。
PLUGIN_REFRESH_MS = 5000

-- 新增/编辑草稿（弹窗字段，set_field 写入）
local draft = { type = "支出", item = "", store = "", amount = "", category = "", subcategory = "", date = "", note = "" }
local editing_id = nil -- 非 nil 时编辑弹窗打开

-- 筛选条件
local f_cat = "全部"
local f_sub = "全部"
local f_kw = ""
local f_from = ""
local f_to = ""

-- 分页
local page = 1
local PAGE_SIZE = 10

-- 统计结果与细分盈亏选择
local result_text = ""
-- 上一次动作的可见结果（成功与**被拒**都要有话）。
-- 只 `focusflow.log` 等于没说：弹窗是先关后发动作的（`ui/js/plugins.js` 的
-- `modalSubmit`），于是校验失败/写库失败的表现是"弹窗关了、列表里没这条"，
-- 一个字都没有 —— 与定时任务那边已修的"被拒时必须说清原因"同一族。
local list_msg = ""
-- 编辑弹窗自己的错误行：失败时弹窗是**盖在页面上的**，只写 `list_msg` 等于把原因
-- 藏在遮罩后面。成功、取消、重新打开编辑、或开始改任一字段时清掉。
local edit_msg = ""
-- 盈亏子页：日期范围（空串 = 这一端不限）+ 下钻出去的那个分类（空串 = 全部分类）。
-- 这一页从统计子页进，返回也回统计子页。
local pl_open = false
local pl_from = ""
local pl_to = ""
local pl_scope = ""
local pl_msg = ""

-- 统计子页：月份只影响子页与月度汇总，不影响下面的列表筛选（列表有自己的日期筛选）
local stats_open = false
local stat_month = os.date("%Y-%m")
local STAT_MONTHS = 12
-- 趋势图/分类榜最多摆几行；图表控件宿主上限 90 点，12 个月足够
local STAT_CAT_ROWS = 8

-- 删除确认：非 nil 时「确认删除」弹窗打开。任何其它动作都会把它清掉（见 on_action）
local pending_del = nil -- { ids = {n...}, sum = 金额合计, missing = 取不到的条数 }

-- 查询扩展
local f_type = "全部"  -- 全部 / 支出 / 收入
local f_sort = "date_desc" -- date_desc / date_asc / amount_desc / amount_asc

-- 快速记账输入框
local q_input = ""

-- 记住上次（弹窗预填）：分类与渠道。持久化在插件自己的 state.json。
local last = { type = "支出", cat = "", sub = "", store = "" }
local defaults_loaded = false

-- 常用模板：一键记固定的一笔。存插件自己的 state.json（JSON 数组），读回时逐条校验。
local tpl_open = false
local tpl_list = {}
local tpl_sel = ""
local tpl_msg = ""
local tpl_gap = "" -- 存储读不出来 / 有条目坏掉：页面上要看得见，不许静默当"没有模板"
local tpl_name = ""
local tpl_syntax = ""
local tpl_loaded = false
local TPL_MAX = 20

-- ===== 月度预算 =====
-- 口径：每月同一份（不按月分别存），只算支出；总预算可以有，也可以只有分类预算。
-- 存插件自己的 state.json 的 budget 键：{ total = 数字, cats = { ["餐饮"] = 数字 } }。
local budget = { total = 0, cats = {} }
local budget_loaded = false
local budget_gap = "" -- 存储读不出来要说清（页面上要看得见）
local budget_open = false
local bud_total_input = ""
local bud_sel = ""
local bud_amount = ""
local bud_msg = ""

-- 「删除分类」的这批记录怎么办：非 nil 时确认弹窗打开（{ name = 分类名, count = 条数 }）
local pending_cat_del = nil
local m_del_mode = "keep"
local m_del_target = ""

-- 结果弹窗标题：月度汇总要带月份，其余沿用「统计结果」
local result_title = "统计结果"

-- 「未分类」在 SQL 里是 COALESCE(NULLIF(category,''), '(未分类)') 那一档；
-- 面板上把它当成一个可选的分类名，才能一键筛出该补分类的那批记录。
local UNCLASSIFIED = "(未分类)"

-- 分类管理面板状态
local manage_open = false
local m_cat = ""
local m_name = "" -- 添加/重命名分类名
local m_type = "both"
-- 「修改分类」弹窗里这一轮没能读出这个分类的类型。true 时下拉里显示的是默认值，
-- 保存必须只改名（第三个参数传空串 = 保持原类型），不许把那个我们不知道的值写回去。
local m_type_unknown = false
local m_sub_name = "" -- 添加/重命名子分类名
local m_edit_old = "" -- 编辑中的原分类名
local m_edit_open = false -- 分类编辑小弹窗
local m_sub_edit_old = "" -- 编辑中的原子分类名
local m_sub_edit_open = false -- 子分类编辑小弹窗

function init()
    focusflow.log("记账本插件已初始化")
end

function cleanup()
    focusflow.log("记账本插件已清理")
end

-- 「面板已关闭」由前端在关闭路径上发来（`ui/js/plugins.js` 的 closePlugin）。
-- 面板关掉并不清空 Lua 状态：以前重开记账面板时 edit_modal / 统计结果弹窗 /
-- 盈亏子页会自己弹出来，人也直接落在分类管理子页上。
-- 刻意**保留**筛选条件与页码（那是用户选的"看哪一批"，不是一次性状态，
-- 要清有「重置」按钮）。
local PANEL_CLOSED = "__panel_closed"

local function reset_transient_state()
    editing_id = nil
    -- 草稿回到"上次那一套"（类型/分类/子分类/渠道），名称/金额/日期/备注清空：
    -- 面板关掉再开，最常发生的是"再记一笔同类"，不是"换一套分类"。
    draft.type = last.type or "支出"; draft.item = ""; draft.store = last.store or ""; draft.amount = ""
    draft.category = last.cat or ""; draft.subcategory = last.sub or ""; draft.date = ""; draft.note = ""
    result_text = ""
    result_title = "统计结果"
    list_msg = ""
    edit_msg = ""
    pl_open = false
    pl_from = ""
    pl_to = ""
    pl_scope = ""
    pl_msg = ""
    manage_open = false
    stats_open = false
    stat_month = os.date("%Y-%m")
    pending_del = nil
    q_input = ""
    m_cat = ""
    m_name = ""
    m_sub_name = ""
    m_edit_old = ""
    m_edit_open = false
    -- 面板关了再开，"这一轮没读出类型"不许还挂着：挂着的话下一次保存会静默不改类型
    m_type_unknown = false
    m_sub_edit_old = ""
    m_sub_edit_open = false
    tpl_open = false
    tpl_sel = ""
    tpl_msg = ""
    tpl_name = ""
    tpl_syntax = ""
end

function _today()
    return os.date("%Y-%m-%d")
end

-- 某一天是否存在（闰年 2 月 29 日这种"数字都对、日子不存在"的写法要挡掉）
local function days_in_month(y, m)
    local lens = { 31, 28, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31 }
    if m == 2 and y % 4 == 0 and (y % 100 ~= 0 or y % 400 == 0) then return 29 end
    return lens[m]
end

-- 日期筛选的规范化：`2026-9-1` / `2026/09/01` / `2026.9.1` / `20260901` 一律收成
-- 补零的 `YYYY-MM-DD`，认不出来返回 nil。
--
-- 为什么两边（面板与宿主 `accounting.normalize_date_filter`）都要做：`purchase_date`
-- 存的是补零形态，而日期筛选是**字符串比较** —— 少一个零就静默漏：
-- `"2026-9-1" > "2026-09-05"`（字节序里 `'9' > '0'`），"从 2026-9-1 起"恰好把
-- 整个九月上旬筛掉，一个错都不报。同一个弹窗里的日期控件却是补零的，
-- 同一列两套口径。面板这一侧还要负责把话说明白（宿主只会"不筛"，没有反馈通道）。
function norm_date(s)
    if type(s) ~= "string" then return nil end
    local t = s:match("^%s*(.-)%s*$")
    if t == "" then return nil end
    local y, m, d = t:match("^(%d+)%D+(%d+)%D+(%d+)$")
    if not y and t:match("^%d%d%d%d%d%d%d%d$") then
        y, m, d = t:sub(1, 4), t:sub(5, 6), t:sub(7, 8)
    end
    if not y then return nil end
    y, m, d = tonumber(y), tonumber(m), tonumber(d)
    if y < 1970 or y > 9999 or m < 1 or m > 12 or d < 1 or d > days_in_month(y, m) then
        return nil
    end
    return string.format("%04d-%02d-%02d", y, m, d)
end

-- 分类清单，连同「这次有没有读全」（空串 = 每一行都读出来了）。
-- 第二个值不能省：下面 `reset_stale_filters` 拿这份清单判「用户筛的分类还在不在」，
-- 于是"库读不动 / 某一行读不出来"会被念成"这个分类被删了"，用户的筛选条件跟草稿
-- 就被一起清零。清单本身照样交出去（下拉里能显示几条显示几条），只是不许据残缺的它下结论。
local function cats()
    local list, why = focusflow.accounting_categories()
    return list or {}, why or ""
end

-- 子分类清单 + 这一轮没答上来的原因（空串 = 答上了）。宿主从前只交回清单，
-- 于是"这一次读不动"与"这个分类没有子分类"是同一张空表 —— 见宿主
-- `subcategories_readout` 的注释与下面那句「暂无子分类」。
local function subs(cat)
    if cat == nil or cat == "" or cat == "全部" then return {}, "" end
    local list, why = focusflow.accounting_subcategories(cat)
    return list or {}, why or ""
end

-- ===== 记住上次（分类/渠道）=====
-- 读不出来只写日志、不挡记账：这是便利功能，不能因为它把面板卡住。
local function store_get_str(key)
    local v, why = focusflow.store.get(key)
    if why ~= nil and why ~= "" then
        focusflow.log("记账：读上次的 " .. key .. " 失败（" .. why .. "），这一次不复用")
        return ""
    end
    if type(v) ~= "string" then return "" end
    return v
end

-- ===== 常用模板 =====
-- 存插件自己的 state.json：一个数组，每项 {name, type, amount, item, cat, sub}。
-- 读回时逐条校验：坏条目要点名跳过（不许把"读不动"说成"没有模板"），也不许静默
-- 接受一份缺金额/缺名称的模板 —— 那种模板按下去只会"记不上"。
local function tpl_bad(why)
    tpl_gap = (tpl_gap == "") and why or (tpl_gap .. "；" .. why)
end

local function load_templates()
    if tpl_loaded then return end
    tpl_loaded = true
    local v, why = focusflow.store.get("templates")
    if why ~= nil and why ~= "" then
        tpl_gap = "模板这次没读出来：" .. why
        return
    end
    if type(v) ~= "table" then return end
    local out = {}
    local dropped = 0
    for _, t in ipairs(v) do
        if type(t) ~= "table" then
            dropped = dropped + 1
        else
            local name = type(t["name"]) == "string" and t["name"] or ""
            local item = type(t["item"]) == "string" and t["item"] or ""
            local amount = tonumber(t["amount"]) or 0
            local rtype = (t["type"] == "支出" or t["type"] == "收入") and t["type"] or ""
            if name == "" or item == "" or amount <= 0 or rtype == "" then
                dropped = dropped + 1
            elseif #out >= TPL_MAX then
                dropped = dropped + 1
            else
                out[#out + 1] = {
                    name = name, type = rtype, amount = amount, item = item,
                    cat = type(t["cat"]) == "string" and t["cat"] or "",
                    sub = type(t["sub"]) == "string" and t["sub"] or "",
                }
            end
        end
    end
    tpl_list = out
    if dropped > 0 then
        tpl_bad("有 " .. dropped .. " 条模板读不懂（缺名称/金额/类型，或超过 "
            .. TPL_MAX .. " 条），已跳过")
    end
end

-- 存回 state.json。失败必须说出来：模板是"下次还能一键记"的东西，静默丢掉等于骗人。
local function save_templates()
    local ok, why = focusflow.store.set("templates", tpl_list)
    if not ok then
        tpl_msg = "模板没存下来：" .. tostring(why or "插件存储写不进去")
        focusflow.log("记账：模板没存下来：" .. tostring(why or "未知原因"))
    end
    return ok
end

-- ===== 预算 =====
-- 与模板同一套：读回校验、读不出来要说出来、写失败也要说出来 ——
-- 一份悄悄丢掉的预算，第二天就会变成"我没设过预算吗"。
local function load_budget()
    if budget_loaded then return end
    budget_loaded = true
    local v, why = focusflow.store.get("budget")
    if why ~= nil and why ~= "" then
        budget_gap = "预算这次没读出来：" .. why
        return
    end
    if type(v) ~= "table" then return end
    local total = tonumber(v["total"]) or 0
    if total < 0 or total ~= total then total = 0 end
    budget.total = total
    local cats_t = v["cats"]
    if type(cats_t) == "table" then
        for name, val in pairs(cats_t) do
            local n = tonumber(val) or 0
            if type(name) == "string" and name ~= "" and n > 0 then
                budget.cats[name] = n
            end
        end
    end
end

local function save_budget()
    local ok, why = focusflow.store.set("budget", budget)
    if not ok then
        bud_msg = "预算没存下来：" .. tostring(why or "插件存储写不进去")
        focusflow.log("记账：预算没存下来：" .. tostring(why or "未知原因"))
    end
    return ok
end

-- 第一帧才去问存储（不在 init 里碰库：插件是启动时加载的，记账库应当按需建）。
local function ensure_defaults()
    if defaults_loaded then return end
    defaults_loaded = true
    local t = store_get_str("last_type")
    if t == "收入" or t == "支出" then last.type = t end
    local cat = store_get_str("last_cat")
    local sub = store_get_str("last_sub")
    local store = store_get_str("last_store")
    if cat ~= "" then
        local all, why = cats()
        if why ~= "" then
            -- 清单没读全 ⇒ 不敢复用：预填一个可能已经被删掉的名字，
            -- 下一次保存就会把记录写进一个不存在的分类。
            focusflow.log("记账：分类清单没读全，上次的分类先不复用：" .. why)
            cat, sub = "", ""
        else
            local found = false
            for _, c in ipairs(all) do if c == cat then found = true end end
            if not found then cat, sub = "", "" end
        end
    end
    if cat ~= "" and sub ~= "" then
        local list, sub_why = subs(cat)
        if sub_why ~= "" then
            sub = ""
        else
            local found = false
            for _, s in ipairs(list) do if s == sub then found = true end end
            if not found then sub = "" end
        end
    end
    if cat == "" then sub = "" end
    last.cat, last.sub, last.store = cat, sub, store
    -- 第一帧就把草稿摆成"上次那一套"（这时用户还没输入任何东西）
    if draft.item == "" and draft.amount == "" and draft.category == "" and draft.store == "" then
        draft.type = last.type
        draft.category = last.cat
        draft.subcategory = last.sub
        draft.store = last.store
    end
    -- 模板与"上次那一套"同一帧读回：面板每次重建都要有这一份，而磁盘只碰一次。
    load_templates()
    load_budget()
end

local function save_defaults()
    local failed = {}
    local function put(key, value)
        local ok, why = focusflow.store.set(key, value)
        if not ok and why ~= nil and why ~= "" then
            failed[#failed + 1] = key .. "：" .. why
        end
    end
    put("last_type", last.type or "支出")
    put("last_cat", last.cat or "")
    put("last_sub", last.sub or "")
    put("last_store", last.store or "")
    if #failed > 0 then
        focusflow.log("记账：上次分类/渠道没存下来（不影响记账）：" .. table.concat(failed, "；"))
    end
end

-- ===== 月份与日期 =====
-- "YYYY-MM" 前/后若干个月（夹到 1970-01 … 9999-12）
local function shift_month(ym, delta)
    local y, m = ym:match("^(%d%d%d%d)%-(%d%d)$")
    if not y then return ym end
    y, m = tonumber(y), tonumber(m) + delta
    while m > 12 do m = m - 12; y = y + 1 end
    while m < 1 do m = m + 12; y = y - 1 end
    if y < 1970 then return "1970-01" end
    if y > 9999 then return "9999-12" end
    return string.format("%04d-%02d", y, m)
end

-- "YYYY-MM-DD" 加减天数：纯日历算法（不借 os.time 的 86400 秒，避开时区/夏令时）
local function date_add(day, delta)
    local y, m, d = day:match("^(%d%d%d%d)%-(%d%d)%-(%d%d)$")
    if not y then return day end
    y, m, d = tonumber(y), tonumber(m), tonumber(d)
    d = d + delta
    while d > days_in_month(y, m) do
        d = d - days_in_month(y, m)
        m = m + 1
        if m > 12 then m = 1; y = y + 1 end
    end
    while d < 1 do
        m = m - 1
        if m < 1 then m = 12; y = y - 1 end
        d = d + days_in_month(y, m)
    end
    return string.format("%04d-%02d-%02d", y, m, d)
end

-- 某个月的第一天 / 最后一天
local function month_bounds(ym)
    local y, m = ym:match("^(%d%d%d%d)%-(%d%d)$")
    if not y then return "", "" end
    y, m = tonumber(y), tonumber(m)
    return string.format("%04d-%02d-01", y, m),
        string.format("%04d-%02d-%02d", y, m, days_in_month(y, m))
end

-- ===== 查询 =====
-- 当前筛选条件 → 宿主那张表的形状。分页与合计共用这一份：少一处口径，
-- 屏幕上「共 N 条」与「支出合计」就会各说一套。
local function query_spec()
    return {
        page = page,
        size = PAGE_SIZE,
        category = f_cat == "全部" and "" or f_cat,
        subcategory = f_sub == "全部" and "" or f_sub,
        keyword = f_kw,
        from = norm_date(f_from) or "",
        to = norm_date(f_to) or "",
        type = f_type == "全部" and "" or f_type,
        sort = f_sort,
    }
end

-- 查询当前页，返回 (records, total, gap)。日期在这里再规范一次：认不出来的写法
-- 不当筛选条件用（面板上另有一行说明是哪一条没认出来）。
local function query_page()
    return focusflow.accounting_query_page(query_spec())
end

-- 同一份筛选的合计（不是这一页）：返回 (支出, 收入, 条数, gap)
local function filter_totals()
    local spec = query_spec()
    spec.page, spec.size = 1, 1
    return focusflow.accounting_filter_totals(spec)
end

-- ===== 快速记账 =====
-- 语法：[+]<金额> <名称...> [分类[/子分类]] [@日期]
-- 第一个词必须是金额（+ 开头 = 收入）；从右往左摘掉 @日期 与 分类[/子分类]，
-- 剩下的按空格拼回名称。分类只能写在名称后面，名称里带空格才不会被吃掉。
local function parse_quick(s)
    local tokens = {}
    for w in (s or ""):gmatch("%S+") do tokens[#tokens + 1] = w end
    if #tokens == 0 then
        return nil, "先写金额和名称（例如 25 午饭 食品饮料/午餐）"
    end
    local first = tokens[1]
    local rtype = "支出"
    if first:sub(1, 1) == "+" then
        rtype = "收入"
        first = first:sub(2)
    end
    local amount = tonumber(first)
    if amount == nil or amount ~= amount or amount == math.huge or amount <= 0 then
        return nil, "第一个词得是金额（例如 25 或 12.50，加号开头表示收入）"
    end
    local all, cat_why = cats()
    local known = {}
    for _, c in ipairs(all) do known[c] = true end
    local date, cat, sub
    local i = #tokens
    while i >= 2 do
        local tok = tokens[i]
        if tok:sub(1, 1) == "@" then
            if date ~= nil then return nil, "日期只能写一次" end
            local d = norm_date(tok:sub(2))
            if not d then
                return nil, "日期「" .. tok:sub(2) .. "」认不出来（写成 @2026-12-05 或省略）"
            end
            date = d
            table.remove(tokens, i)
        elseif cat == nil then
            local c, sb = tok:match("^(.-)/(.*)$")
            if c then
                if c == "" or sb == "" then
                    return nil, "分类写成「分类/子分类」两截（例如 食品饮料/午餐）"
                end
                cat, sub = c, sb
                table.remove(tokens, i)
            elseif known[tok] then
                cat = tok
                table.remove(tokens, i)
            end
        end
        i = i - 1
    end
    if #tokens < 2 then
        return nil, "金额后面要有名称（例如 25 午饭）"
    end
    local item = table.concat(tokens, " ", 2)
    if cat ~= nil and not known[cat] and cat_why == "" then
        return nil, "分类「" .. cat .. "」不在分类清单里（要新建请去「分类管理」）"
    end
    if cat ~= nil and sub ~= nil and sub ~= "" and known[cat] then
        local list, sub_why = subs(cat)
        if sub_why == "" then
            local found = false
            for _, x in ipairs(list) do if x == sub then found = true end end
            if not found then
                local names = #list > 0 and table.concat(list, "、") or "（这个分类还没有子分类）"
                return nil, "分类「" .. cat .. "」下没有子分类「" .. sub .. "」（现有：" .. names .. "）"
            end
        end
    end
    return {
        rtype = rtype,
        amount = amount,
        item = item,
        category = cat or "",
        subcategory = sub or "",
        date = date or _today(),
    }
end

-- 概览的 gap 里有没有某一段（宿主按段给前缀，见 accounting::overview）
local function ov_gap_has(gap, needle)
    return gap ~= nil and gap ~= "" and string.find(gap, needle, 1, true) ~= nil
end

-- 「确认删除」弹窗的正文
local function delete_modal_text()
    if pending_del == nil then return "" end
    local lines = {
        "将删除 " .. #pending_del.ids .. " 条记录，金额合计 " .. string.format("%.2f", pending_del.sum) .. "。",
        "删除后不能撤销。",
    }
    if pending_del.missing > 0 then
        lines[#lines + 1] = "另有 " .. pending_del.missing .. " 条取不到（可能已被别处删掉），这次不会处理。"
    end
    return table.concat(lines, "\n")
end

local function clamp_page(total)
    local pages = math.max(1, math.ceil(total / PAGE_SIZE))
    if page > pages then page = pages end
    if page < 1 then page = 1 end
    return pages
end

local function fmt2(v)
    return string.format("%.2f", v or 0)
end

local function fmt_net(v)
    if v == nil then v = 0 end
    if v > 0 then return string.format("+%.2f", v) end
    return string.format("%.2f", v)
end

-- ===== 预算：读数 =====
-- 本月某一分类的支出：概览的分类排行里找；找不到 = 这个月这一类没花（不是"读不出来"）。
-- ov.cats 只收"支出 > 0"的分类，所以"不在表里"与 0 是同一件事。
local function cat_spent(ov, name)
    if ov == nil or ov.cats == nil then return 0 end
    for _, c in ipairs(ov.cats) do
        if c["category"] == name then return tonumber(c["expense"]) or 0 end
    end
    return 0
end

-- 总预算那一句进度话；预算没设就交空串（调用方据此不摆那一行）。
local function budget_progress_text(total, used)
    if total <= 0 then return "" end
    local pct = used / total * 100
    if used > total then
        return string.format("预算 %s：已用 %s（%.1f%%），已超支 %s",
            fmt2(total), fmt2(used), pct, fmt2(used - total))
    end
    return string.format("预算 %s：已用 %s（%.1f%%），还剩 %s",
        fmt2(total), fmt2(used), pct, fmt2(total - used))
end

-- 分类预算要摆的名字：先按分类清单的顺序，再补上"预算还挂着但分类已被删"的名字
-- （那些预算不摆出来就永远清不掉）。
local function budget_cat_names()
    local names, seen = {}, {}
    for _, c in ipairs(cats()) do
        if not seen[c] then seen[c] = true; names[#names + 1] = c end
    end
    for name in pairs(budget.cats) do
        if not seen[name] then seen[name] = true; names[#names + 1] = name end
    end
    return names
end

-- 分类/子分类被改名或删除之后，筛选条件里存的还是老名字。
--
-- 后果有两句、而且互相加重：
-- ① SQL 按老名字筛 → 列表"共 0 条"，用户以为**记录被删了**；
-- ② `<select>` 拿到一个不在 options 里的 value 时，浏览器会退回显示第一项
--    （也就是"全部"，见 `ui/js/plugins.js` 渲染 select 的地方）—— 于是下拉说"全部"、
--    列表却是空的，两边各说一套，比单纯显示 0 条更难看懂。
-- 弹窗草稿里的分类同样会悬空：留着它，下一次"保存"就会把记录写进一个**已经不存在的分类**。
local function reset_stale_filters()
    local all, why = cats()
    if why ~= "" then
        -- 清单没读全 ⇒ 一个字都不改。这里要清的是用户手选的筛选条件与弹窗草稿：
        -- 一次瞬时读不动就把它们清零，比留着那个"也许已经不存在的名字"更难解释，
        -- 而且下一次读全了还会照常校正。界面上另有一行说明这次没读全。
        return
    end
    local valid = {}
    local sub_of = {}
    for _, c in ipairs(all) do
        valid[c] = true
        local set = {}
        local list, sub_why = subs(c)
        if sub_why ~= "" then
            -- 这一类的子分类没读全 ⇒ 整个校正一个字都不做。下面判「筛选条件还在不在」
            -- 用的就是这份残缺清单：一次瞬时读不动就会把用户手选的子分类清零、
            -- 列表当场从"只看这一类"变成"整类都显示"，而屏上没有一句说为什么。
            -- 从前这里只管了分类那一半（上面那句 return），子分类这一半漏了。
            return
        end
        for _, x in ipairs(list) do
            set[x] = true
        end
        sub_of[c] = set
    end
    -- 「未分类」不是分类表里的名字，但它是筛选栏里常驻的一项：永远有效。
    if f_cat ~= "全部" and f_cat ~= UNCLASSIFIED and not valid[f_cat] then
        f_cat = "全部"
        f_sub = "全部"
        page = 1
    elseif f_cat ~= UNCLASSIFIED and f_sub ~= "全部"
        and not (sub_of[f_cat] and sub_of[f_cat][f_sub]) then
        f_sub = "全部"
        page = 1
    end
    -- 盈亏子页下钻的那个分类被删了：退回"全部分类"，别拿一张空表冒充"这个分类没有账"。
    if pl_scope ~= "" and pl_scope ~= UNCLASSIFIED and not valid[pl_scope] then
        pl_scope = ""
    end
    if draft.category ~= "" and not valid[draft.category] then
        draft.category = ""
        draft.subcategory = ""
    end
    if m_cat ~= "" and not valid[m_cat] then
        m_cat = ""
    end
    -- 记住的那一套也要过同一把尺子：分类被删了还预填它，下一次保存就会写进一个
    -- 不存在的分类（弹窗上看不出来，因为下拉会退回"（无）"以外的第一项）。
    if last.cat ~= "" and not valid[last.cat] then
        last.cat = ""
        last.sub = ""
    end
end

-- 汇总类报告的「这份数能不能当结论」头一句。三个读数口（月度汇总、分类盈亏、细分盈亏）
-- 都从这里出声：一次读不动不许被印成一份格式完整的零报告 —— 那等于对用户说
-- 「这个月没花钱」「这些分类一条记录都没有」，而宿主根本没读到。
-- 交回 `true` = 这次没读全，调用方据此别再往下说「暂无数据」那两句结论。
local function gap_head(lines, gap)
    if gap == nil or gap == "" then
        return false
    end
    lines[#lines + 1] = "  这份数没读全：" .. tostring(gap)
    return true
end

-- 月度汇总的每一格要不要念「读不出来」。宿主按字段给原因（"支出合计读不出来：…"），
-- 而库打不开/月份写错时整份都不可用、原因里不含任何字段名 —— 那一档每格都不许给数。
local SUMMARY_FIELDS = { "支出合计", "收入合计", "条数", "分类明细" }
local function summary_field_failed(gap, label)
    if gap == nil or gap == "" then
        return false
    end
    local named = false
    for _, key in ipairs(SUMMARY_FIELDS) do
        if string.find(gap, key, 1, true) then
            named = true
            break
        end
    end
    if not named then
        return true
    end
    return string.find(gap, label, 1, true) ~= nil
end

function on_action(id)
    if id == PANEL_CLOSED then
        reset_transient_state()
        return
    end
    -- 除了删除这一族，任何动作都取消"待确认删除"：用户去点了别的，
    -- 就不该还把上一次的删除意图挂在屏上（下一次「删除」要重新确认）。
    if not id:match("^del_") then
        pending_del = nil
    end
    -- 同上：「删除分类」的确认也只活在这一族动作里，用户点了别的就不再挂着。
    if id ~= "m_del_cat_confirm" and id ~= "m_del_cat_cancel" then
        pending_cat_del = nil
    end
    if id == "del_confirm" then
        local pending = pending_del
        if pending == nil then
            list_msg = "没有待确认的删除（刷新后再试）"
            return
        end
        local deleted, failed = 0, 0
        for _, rid in ipairs(pending.ids) do
            if focusflow.accounting_delete(rid) then
                deleted = deleted + 1
            else
                failed = failed + 1
            end
        end
        pending_del = nil
        if deleted > 0 then focusflow.log("已删除 " .. deleted .. " 条记录") end
        -- 每次删除都要写一句结论：成功失败都写，上一句"没删掉"不许挂在页上。
        if failed == 0 and pending.missing == 0 then
            list_msg = "已删除 " .. deleted .. " 条记录"
        else
            local head = ""
            if deleted > 0 then head = "删掉了 " .. deleted .. " 条，" end
            list_msg = head .. "这 " .. (failed + pending.missing)
                .. " 条没删掉（记录可能已被别处删掉，或记账库正被占用），刷新后还在的就是没删掉的"
            focusflow.log("删除有失败：成功 " .. deleted .. " 条，失败 " .. failed .. " 条")
        end
        local _, total = query_page()
        clamp_page(total)
        return
    elseif id == "del_cancel" then
        pending_del = nil
        list_msg = "已取消删除"
        return
    end
    if id == "page_prev" then
        if page > 1 then page = page - 1 end
    elseif id == "page_next" then
        local _, total = query_page()
        local pages = math.max(1, math.ceil(total / PAGE_SIZE))
        if page < pages then page = page + 1 end
    elseif id == "do_query" then
        page = 1
    elseif id == "reset_query" then
        f_cat = "全部"; f_sub = "全部"; f_kw = ""; f_from = ""; f_to = ""
        f_type = "全部"; f_sort = "date_desc"
        page = 1
    elseif id == "add_record" then
        local amount = tonumber(draft.amount) or 0
        if draft.item == "" or amount <= 0 then
            list_msg = "没保存：请填写名称，金额要大于 0（小数写 12.50 这种，别写 1,234）"
            focusflow.log("请填写名称和有效金额")
            return
        end
        local backdated = false
        if draft.date == "" then
            draft.date = _today()
        else
            -- 「排在后面页」只在它比今天**早**时成立：列表是 purchase_date 降序，
            -- 比今天晚的日期反而排在第 1 页最前。原先写 `~=`，于是记一笔明天的账
            -- 也被当成补记 —— 提示让人去翻后面的页，而它就在眼前这页的第一行。
            -- 比较前先 norm_date 收成补零形态（与宿主写入时同一把尺子），否则
            -- `2026-9-1` 这种没补零的串按字节序会被判成「不早于今天」。
            local nd = norm_date(draft.date)
            backdated = nd ~= nil and nd < _today()
        end
        local new_id, why = focusflow.accounting_add(
            draft.type, draft.item, draft.store, draft.date, amount,
            draft.category, draft.subcategory, draft.note
        )
        if new_id > 0 then
            list_msg = "已保存 #" .. tostring(new_id) .. "：" .. draft.date .. " " .. draft.item
            focusflow.log("已添加记录 #" .. tostring(new_id))
            local saved_date = draft.date
            -- 名称/金额/备注/日期清空；类型与分类/渠道留着 —— 下一次打开弹窗就是"上次那一套"。
            draft.item = ""; draft.amount = ""; draft.date = ""; draft.note = ""
            last.type = draft.type
            if draft.category ~= "" then
                last.cat, last.sub = draft.category, draft.subcategory
            end
            last.store = draft.store
            save_defaults()
            -- 列表是 `ORDER BY purchase_date DESC, id DESC`（accounting.rs 的
            -- get_expenses_page），**不是 id 降序**：补记一笔上个月的账时它压根不在
            -- 首页，而旧代码无条件跳第 1 页 —— 用户看到"保存过了却没这条"，
            -- 于是再点一次保存，造出重复记录。只有当天的记录才保证落在首页。
            if not backdated then
                page = 1
            else
                list_msg = list_msg .. "（记在 " .. saved_date .. "，按日期排在后面页，用日期筛选能找到）"
            end
        else
            -- 宿主的 `accounting_add` 现在把「哪条规则拒的」一起交回来（打不开库／
            -- 类型不在允许值／日期不可识别／写入本身失败是四件事）。原先四个败法在
            -- 这里都只显示同一句「库正被占用或打不开」，而当天最常见的一档其实是日期
            -- 档位：用户照着提示去关占用他的库，改完再点一次还是同一句。
            local reason = why ~= "" and why or "记账库写入失败（库正被占用或打不开）"
            list_msg = "没保存：" .. reason .. "，没有生成记录"
            focusflow.log("记账没保存：" .. reason)
        end
    elseif id == "save_edit" then
        if editing_id == nil then return end
        local amount = tonumber(draft.amount) or 0
        if draft.item == "" or amount <= 0 then
            -- 刻意不清 editing_id：弹窗带着原草稿重新开出来，改完就能再保存
            list_msg = "没保存：请填写名称，金额要大于 0（小数写 12.50 这种，别写 1,234）"
            edit_msg = list_msg
            focusflow.log("请填写名称和有效金额")
            return
        end
        local ok, why = focusflow.accounting_update(
            editing_id, draft.type, draft.item, draft.store,
            draft.date == "" and _today() or draft.date, amount,
            draft.category, draft.subcategory, draft.note
        )
        if ok then
            local updated = editing_id
            list_msg = "已更新记录 #" .. tostring(updated)
            edit_msg = ""
            focusflow.log("已更新记录 #" .. tostring(updated))
            editing_id = nil
            -- 清空一次性的内容，保留"上次那一套"（与新增成功同一口径）
            draft.item = ""; draft.amount = ""; draft.date = ""; draft.note = ""
            last.type = draft.type
            if draft.category ~= "" then
                last.cat, last.sub = draft.category, draft.subcategory
            end
            last.store = draft.store
            save_defaults()
            -- 改日期（或改成当前筛选不再命中的分类/名称）会把这条移出**当前这一页**：
            -- 列表按 `purchase_date DESC, id DESC` 排。只回一句「已更新」而列表里没有它，
            -- 用户多半以为没存上、再改一遍 —— 与 add_record 那条同族（那条早修过：
            -- 当天记录跳回第 1 页，补记的记录说明排在后面页）。
            -- 判据是"再查一次当前页里还有没有它"，而不是在 Lua 里重抄一遍 SQL 的筛选条件。
            local still_here = false
            for _, r in ipairs(query_page()) do
                if tonumber(r["id"]) == updated then
                    still_here = true
                    break
                end
            end
            if not still_here then
                page = 1
                list_msg = list_msg
                    .. "（按当前筛选或日期排序，它已不在这一页，已回到第 1 页；找不到就用日期或关键词筛选）"
            end
        else
            -- 宿主的第二个返回值说清是哪条规则拒的（日期不认／类型不合法／这条已经不
            -- 在／库打不开）。以前四种念成同一句「写入失败（库被占用或记录已被删除）」，
            -- 而最常见的一种是日期框里少打两个零 —— 那句提示把人支去看一个根本不存在的
            -- 库占用。宿主没说原因（旧宿主／nil）时才退回那句。
            local reason = why ~= "" and why or "写入失败（库被占用或记录已被删除）"
            list_msg = "没更新 #" .. tostring(editing_id) .. "：" .. reason
            edit_msg = list_msg
            focusflow.log("记账没更新 #" .. tostring(editing_id) .. "：" .. reason)
        end
    elseif id:match("^edit_") then
        -- 支持多选拼出来的 id（edit_42,43），但修改一次只能一条：
        -- 从前 tonumber("42,43") 是 nil ⇒ 直接 return，按了等于没按。
        local sel = id:sub(6)
        if sel:find(",", 1, true) then
            list_msg = "一次只能改一条：请只选一行，再按「修改」"
            return
        end
        local rid = tonumber(sel)
        if not rid then return end
        local rec, why = focusflow.accounting_get(rid)
        if rec then
            draft.type = rec["type"]
            draft.item = rec["item"]
            draft.store = rec["store"]
            draft.amount = tostring(rec["amount"])
            draft.category = rec["category"]
            draft.subcategory = rec["subcategory"]
            draft.date = rec["date"]
            draft.note = rec["note"]
            editing_id = rid
            edit_msg = ""
        elseif why ~= "" then
            -- 读不出来时弹窗开不了（`editing_id` 仍是 nil），从前这一下就是"按了没反应"；
            -- 更糟的是草稿里躺着上一条的内容，下一次保存会改到别的记录上。
            list_msg = "没打开 #" .. tostring(rid) .. "：" .. why
            focusflow.log("记账编辑没打开 #" .. tostring(rid) .. "：" .. why)
        else
            list_msg = "没打开 #" .. tostring(rid) .. "：这一条已经不在了（可能刚被删掉）"
            focusflow.log("记账编辑没打开 #" .. tostring(rid) .. "：这一条已经不在了")
        end
    elseif id:match("^del_") then
        -- 支持多选：id 形如 del_42,43。**这里只立状态、不删**：真正的删除在
        -- del_confirm 那一支（确认弹窗里带条数与金额合计）。
        local ids, sum, missing = {}, 0, 0
        local raw = id:sub(5)
        if raw == "" then
            pending_del = nil
            list_msg = "没有选中任何记录：先在列表里点一行，再按「删除」"
            return
        end
        for rid in raw:gmatch("([^,]+)") do
            local n = tonumber(rid)
            if n == nil then
                missing = missing + 1
            else
                local rec, why = focusflow.accounting_get(n)
                if rec then
                    ids[#ids + 1] = n
                    sum = sum + (tonumber(rec["amount"]) or 0)
                else
                    missing = missing + 1
                    if why ~= nil and why ~= "" then
                        focusflow.log("记账：删除前读 #" .. n .. " 失败：" .. why)
                    end
                end
            end
        end
        if #ids == 0 then
            pending_del = nil
            list_msg = "这 " .. missing .. " 条没删掉（记录可能已被别处删掉，或记账库正被占用）"
        else
            pending_del = { ids = ids, sum = sum, missing = missing }
            list_msg = ""
        end
    elseif id:match("^days_") then
        -- 支持多选：id 形如 days_42,43
        local list = id:sub(6)
        local lines = {}
        local misses = {}
        local asked = 0
        for rid in list:gmatch("([^,]+)") do
            local n = tonumber(rid)
            if n then
                asked = asked + 1
                local rec, rec_why = focusflow.accounting_get(n)
                -- 第二个值是「这一条为什么没答上」：原先宿主只交答案，没命中就一行都不拼，
                -- 而下面那句 `result_text ~= ""` 才开弹窗 ⇒ "没填日期"、"库被别处占着"、
                -- "这条已被删掉" 三种结局在用户眼里都是"这个按钮按了没反应"。
                local data, why = focusflow.accounting_days_ago({ n })
                if data and data[1] then
                    local d = data[1]
                    local name = (rec and rec["item"]) or ("#" .. tostring(n))
                    if (not rec) and rec_why and rec_why ~= "" then
                        -- 名字回退成编号时要说清为什么：读不出来与已被删掉不是一回事。
                        misses[#misses + 1] = rec_why
                    end
                    -- 负数是宿主的"日期在未来"约定：明天的账不叫"距今 0 天"
                    -- （那与今天同一句话），要说清还有几天。
                    if d["days"] < 0 then
                        lines[#lines + 1] = "《" .. name .. "》 还有 " .. tostring(-d["days"])
                            .. " 天（日期在未来）"
                    elseif d["years"] > 0 then
                        lines[#lines + 1] = "《" .. name .. "》 距今 " .. d["years"] .. " 年 " .. d["days"] .. " 天"
                    else
                        lines[#lines + 1] = "《" .. name .. "》 距今 " .. d["days"] .. " 天"
                    end
                end
                -- 宿主交回的原因一律贴出来：就算这一条答上了，它同时说的话也不能被丢掉
                for _, w in ipairs(why or {}) do
                    misses[#misses + 1] = w
                end
            else
                misses[#misses + 1] = "选中的编号「" .. tostring(rid) .. "」不是数字，没去查"
            end
        end
        if asked == 0 and #misses == 0 then
            misses[#misses + 1] = "没有选中任何记录：先在列表里点一行，再按「距今多久」"
        end
        if #misses > 0 then
            lines[#lines + 1] = ""
            lines[#lines + 1] = "这几条没算出来："
            for _, w in ipairs(misses) do
                lines[#lines + 1] = "  " .. w
            end
        end
        result_text = table.concat(lines, "\n")
    elseif id == "monthly_detail" then
        -- 跟随统计子页的月份：翻到上个月再点「月度汇总」，看到的必须是上个月。
        local ym = stat_month
        result_title = "月度汇总 " .. ym
        local expense, income, count, stats, gap = focusflow.accounting_monthly_detail(ym)
        local lines = { "【" .. ym .. " 月度汇总】" }
        local partial = gap_head(lines, gap)
        -- 没读全时那几格按原因分头说话：库打不开是整份不可用，单条合计读不动时
        -- 另外两条仍是真数。原先前四行无条件按 0 印，与上一句"没读全"自相矛盾。
        local function money_line(label, field, value)
            if summary_field_failed(gap, field) then
                return "  " .. label .. "：读不出来"
            end
            return "  " .. label .. "：" .. fmt2(value)
        end
        lines[#lines + 1] = money_line("总支出", "支出合计", expense)
        lines[#lines + 1] = money_line("总收入", "收入合计", income)
        if summary_field_failed(gap, "支出合计") or summary_field_failed(gap, "收入合计") then
            lines[#lines + 1] = "  净额：读不出来"
        else
            lines[#lines + 1] = "  净额：" .. fmt_net(income - expense)
        end
        if summary_field_failed(gap, "条数") then
            lines[#lines + 1] = "  记录数：读不出来"
        else
            lines[#lines + 1] = "  记录数：" .. tostring(count)
        end
        -- 环比：三种"算不出来"各有专句 —— 上月没有记录不编 +100%，上月没读全不给假百分比。
        if summary_field_failed(gap, "支出合计") then
            lines[#lines + 1] = "  较上月：这次的支出没读全，不算"
        elseif expense <= 0 then
            lines[#lines + 1] = "  较上月：本月还没有支出"
        else
            local prev_ym = shift_month(ym, -1)
            local p_expense, _, _, _, p_gap = focusflow.accounting_monthly_detail(prev_ym)
            if p_gap ~= nil and p_gap ~= "" then
                lines[#lines + 1] = "  较上月：上月没读全，环比这次不算（" .. p_gap .. "）"
            elseif p_expense <= 0 then
                lines[#lines + 1] = "  较上月：上月没有支出记录，环比不适用"
            else
                local pct = (expense - p_expense) / p_expense * 100
                if math.abs(pct) < 0.05 then
                    lines[#lines + 1] = string.format("  较上月：基本持平（上月 %s）", fmt2(p_expense))
                else
                    lines[#lines + 1] = string.format(
                        "  较上月：支出 %+.1f%%（上月 %s）", pct, fmt2(p_expense))
                end
            end
        end
        lines[#lines + 1] = ""
        if stats and #stats > 0 then
            lines[#lines + 1] = "分类明细（净额，收入为正/支出为负）："
            for _, s in ipairs(stats) do
                lines[#lines + 1] = "  " .. s["category"] .. ": " .. fmt_net(s["net"])
            end
        elseif partial then
            -- 没读全的那一次不许说「本月暂无」：库里可能正躺着这个月的明细
            lines[#lines + 1] = "分类明细这一次没列出来（见上面那句原因），这不算「本月没有明细」"
        else
            lines[#lines + 1] = "（本月暂无分类明细）"
        end
        result_text = table.concat(lines, "\n")
    elseif id == "cat_profit" then
        -- 从统计子页进盈亏子页：默认全时段（与改造前那张文字报表同一份数），
        -- 再一键收窄；下钻状态每次进来都复位。
        pl_open = true
        pl_scope = ""
        pl_msg = ""
        pl_from, pl_to = "", ""
    elseif id == "pl_close" then
        pl_open = false
    elseif id == "pl_back" then
        pl_scope = ""
        pl_msg = ""
    elseif id == "pl_range" then
        pl_from, pl_to = month_bounds(os.date("%Y-%m"))
    elseif id == "pl_range_last" then
        pl_from, pl_to = month_bounds(shift_month(os.date("%Y-%m"), -1))
    elseif id == "pl_range_30d" then
        pl_from = date_add(_today(), -29)
        pl_to = _today()
    elseif id == "pl_range_year" then
        local y = os.date("%Y")
        pl_from, pl_to = y .. "-01-01", y .. "-12-31"
    elseif id == "pl_range_all" then
        pl_from, pl_to = "", ""
    elseif id == "open_tpl" then
        tpl_open = true
        stats_open = false
        manage_open = false
        tpl_msg = ""
        tpl_sel = ""
    elseif id == "close_tpl" then
        tpl_open = false
    elseif id == "tpl_add" then
        load_templates()
        local name = (tpl_name or ""):match("^%s*(.-)%s*$")
        if name == "" then
            tpl_msg = "没存模板：先写个模板名（例如 午饭）"
            return
        end
        for _, t in ipairs(tpl_list) do
            if t.name == name then
                tpl_msg = "没存模板：已经有叫「" .. name .. "」的模板了（先删掉旧的）"
                return
            end
        end
        if #tpl_list >= TPL_MAX then
            tpl_msg = "没存模板：最多 " .. TPL_MAX .. " 条（先删一条）"
            return
        end
        -- 内容沿用快速记账那套写法：分类/子分类照现有清单校验，日期不存（记的时候写今天）
        local rec, why = parse_quick(tpl_syntax)
        if not rec then
            tpl_msg = "没存模板：" .. tostring(why)
            return
        end
        tpl_list[#tpl_list + 1] = {
            name = name, type = rec.rtype, amount = rec.amount, item = rec.item,
            cat = rec.category, sub = rec.subcategory,
        }
        if save_templates() then
            tpl_msg = "已存模板「" .. name .. "」：" .. rec.item .. " " .. fmt2(rec.amount)
    tpl_name = ""
    tpl_syntax = ""
    budget_open = false
    bud_msg = ""
    bud_sel = ""
    bud_amount = ""
    bud_total_input = ""
    pending_cat_del = nil
    m_del_mode = "keep"
    m_del_target = ""
end
    elseif id == "tpl_del_sel" then
        local idx = tonumber(tpl_sel) or 0
        if idx < 1 or idx > #tpl_list then
            tpl_msg = "先在模板列表里点一行，再按「删除」"
            return
        end
        local name = tpl_list[idx].name
        table.remove(tpl_list, idx)
        save_templates()
        tpl_sel = ""
        tpl_msg = "已删除模板「" .. name .. "」"
    elseif id == "tpl_use" then
        local idx = tonumber(tpl_sel) or 0
        if idx < 1 or idx > #tpl_list then
            tpl_msg = "先在模板列表里点一行，再按「记一笔」"
            return
        end
        local t = tpl_list[idx]
        -- 模板里的分类/子分类可能已经被删掉：不许照旧写进一个不存在的分类
        local all, cat_why = cats()
        if t.cat ~= "" then
            if cat_why ~= "" then
                tpl_msg = "没记上：分类清单这次没读全（" .. cat_why .. "），先刷新再试"
                return
            end
            local found = false
            for _, c in ipairs(all) do if c == t.cat then found = true end end
            if not found then
                tpl_msg = "没记上：模板「" .. t.name .. "」里的分类「" .. t.cat
                    .. "」已经不在分类清单里了（删掉这条模板重新存一个）"
                return
            end
        end
        if t.cat ~= "" and t.sub ~= "" then
            local list, sub_why = subs(t.cat)
            if sub_why ~= "" then
                tpl_msg = "没记上：子分类清单这次没读全（" .. sub_why .. "），先刷新再试"
                return
            end
            local found = false
            for _, x in ipairs(list) do if x == t.sub then found = true end end
            if not found then
                tpl_msg = "没记上：模板「" .. t.name .. "」里的子分类「" .. t.sub
                    .. "」已经不在「" .. t.cat .. "」下了（删掉这条模板重新存一个）"
                return
            end
        end
        -- 渠道不存进模板（存了就是一次性的旧值）：沿用"上次的渠道"，与快速记账同一条规矩
        local new_id, add_why = focusflow.accounting_add(
            t.type, t.item, last.store or "", _today(), t.amount, t.cat, t.sub, "")
        if new_id > 0 then
            list_msg = "已按模板「" .. t.name .. "」记一笔 #" .. new_id .. "："
                .. _today() .. " " .. t.item .. " " .. fmt2(t.amount)
            if (last.store or "") ~= "" then
                list_msg = list_msg .. " · 渠道沿用：" .. last.store
            end
            tpl_open = false
            page = 1
            focusflow.log("按模板记账 #" .. tostring(new_id))
        else
            local reason = add_why ~= nil and add_why ~= "" and add_why
                or "记账库写入失败（库正被占用或打不开）"
            tpl_msg = "没记上：" .. reason
            focusflow.log("按模板记账没保存：" .. reason)
        end
    elseif id == "open_budget" then
        budget_open = true
        stats_open = false
        tpl_open = false
        manage_open = false
        pl_open = false
        bud_msg = ""
        bud_sel = ""
        bud_amount = ""
        bud_total_input = budget.total > 0 and fmt2(budget.total) or ""
    elseif id == "close_budget" then
        budget_open = false
    elseif id == "bud_save_total" then
        local raw = (bud_total_input or ""):match("^%s*(.-)%s*$")
        local n = 0
        if raw ~= "" then
            n = tonumber(raw) or -1
            if n < 0 then
                bud_msg = "没存：总预算要写一个不小于 0 的数字（留空 = 不设总预算）"
                return
            end
        end
        budget.total = n
        if save_budget() then
            bud_msg = n > 0
                and ("总预算已存：" .. fmt2(n) .. "（每月同一份，只算支出）")
                or "总预算已清空（分类预算不受影响）"
        end
    elseif id == "bud_set" then
        if bud_sel == "" then
            bud_msg = "先在分类预算表里点一行，再填金额"
            return
        end
        local raw = (bud_amount or ""):match("^%s*(.-)%s*$")
        local n = tonumber(raw)
        if n == nil or n <= 0 then
            bud_msg = "没存：分类预算要写一个大于 0 的数字"
            return
        end
        budget.cats[bud_sel] = n
        if save_budget() then
            bud_msg = "分类 [" .. bud_sel .. "] 的预算已存：" .. fmt2(n)
        end
    elseif id == "bud_clear" then
        if bud_sel == "" then
            bud_msg = "先在分类预算表里点一行"
            return
        end
        if budget.cats[bud_sel] == nil then
            bud_msg = "分类 [" .. bud_sel .. "] 本来就没有预算"
            return
        end
        budget.cats[bud_sel] = nil
        if save_budget() then
            bud_msg = "分类 [" .. bud_sel .. "] 的预算已清掉"
        end
    elseif id == "cancel_edit" then
        -- 取消编辑：清空编辑状态（弹窗由前端关闭）
        editing_id = nil
        edit_msg = ""
    elseif id == "open_stats" then
        pl_open = false
        stats_open = true
        manage_open = false
        stat_month = os.date("%Y-%m")
    elseif id == "close_stats" then
        stats_open = false
    elseif id == "stat_prev" then
        stat_month = shift_month(stat_month, -1)
    elseif id == "stat_next" then
        stat_month = shift_month(stat_month, 1)
    elseif id == "stat_today" then
        stat_month = os.date("%Y-%m")
    elseif id == "range_month" or id == "range_last_month" then
        local ym = id == "range_month" and os.date("%Y-%m") or shift_month(os.date("%Y-%m"), -1)
        f_from, f_to = month_bounds(ym)
        page = 1
    elseif id == "range_7d" or id == "range_30d" then
        local n = id == "range_7d" and 7 or 30
        f_from = date_add(_today(), -(n - 1))
        f_to = _today()
        page = 1
    elseif id == "range_year" then
        local y = os.date("%Y")
        f_from, f_to = y .. "-01-01", y .. "-12-31"
        page = 1
    elseif id == "range_all" then
        f_from, f_to = "", ""
        page = 1
    elseif id == "q_save" then
        local rec, why = parse_quick(q_input)
        if not rec then
            list_msg = "没记上：" .. why
            return
        end
        -- 分类不沿用上次（错分类比"未分类"更难发现）；渠道沿用，并在结果里说出来。
        local new_id, add_why = focusflow.accounting_add(
            rec.rtype, rec.item, last.store or "", rec.date, rec.amount,
            rec.category, rec.subcategory, ""
        )
        if new_id > 0 then
            local where
            if rec.category ~= "" then
                where = "（" .. rec.category .. (rec.subcategory ~= "" and "/" .. rec.subcategory or "") .. "）"
            else
                where = "（没写分类，可用「未分类」筛出来补）"
            end
            list_msg = "已记一笔 #" .. new_id .. "：" .. rec.date .. " " .. rec.item .. " "
                .. fmt2(rec.amount) .. where
            if (last.store or "") ~= "" then
                list_msg = list_msg .. " · 渠道沿用：" .. last.store
            end
            if rec.category ~= "" then
                last.cat = rec.category
                last.sub = rec.subcategory
            end
            save_defaults()
            q_input = ""
            -- 补记的（日期早于今天）不跳回第 1 页：它本来就排在后面的页里
            if not (rec.date < _today()) then page = 1 end
            focusflow.log("快速记账 #" .. tostring(new_id))
        else
            local reason = add_why ~= nil and add_why ~= "" and add_why or "记账库写入失败（库正被占用或打不开）"
            list_msg = "没记上：" .. reason
            focusflow.log("快速记账没保存：" .. reason)
        end
    elseif id == "open_manage" then
        manage_open = true
        stats_open = false
        local all = cats()
        if m_cat == "" and #all > 0 then m_cat = all[1] end
    elseif id == "close_manage" then
        manage_open = false
    elseif id == "m_add_cat" then
        -- 宿主那边现在也会拒（add_category 已 trim + 拒空），但 `accounting_category_add`
        -- 只回一个 id、没有原因串，所以下面那句 `msg` 恒为 nil —— 界面只会显示
        -- "添加分类失败：" 四个字。空名/纯空格在这里就拦下，才能说清是哪一种。
        m_name = (m_name or ""):match("^%s*(.-)%s*$")
        if m_name == "" then
            result_text = "分类名不能是空的（也别只打空格）"
            return
        end
        local ok, msg = focusflow.accounting_category_add(m_name, m_type)
        result_text = (ok and ok > 0 and "分类 [" .. m_name .. "] 已添加") or ("添加分类失败：" .. tostring(msg or ""))
        if ok and ok > 0 then m_cat = m_name; m_name = "" end
    -- 前端契约：sel 按钮的动作 id = 按钮 id 直接拼接选中项（无分隔符），
    -- 例如 "m_edit_cat_sel" .. "食品饮料"。因此模式不能带尾部下划线，
    -- 且 sub(N) 的起点就是按钮 id 长度的 +1。
    elseif id:match("^m_edit_cat_sel") then
        -- 顶部"修改分类"（基于选中的分类行）
        local name = id:sub(15)
        if name == "" then return end
        m_edit_old = name
        m_name = name
        local t, why = focusflow.accounting_category_type(name)
        -- 第二个值是"这一轮到底答没答上"（宿主返回 (类型, 原因)）。旧写法只取第一个值：
        -- 读不出来时它是空串，`if t ~= ""` 不成立 ⇒ 下拉留着**上一个分类**的类型显示，
        -- 而用户按保存就把那个旧值写进了这个分类 —— 一句错都没报。
        m_type_unknown = why ~= nil and why ~= ""
        if m_type_unknown then
            m_type = "both"
            result_text = "分类 [" .. name
                .. "] 的类型这一轮读不出来：" .. why
                .. "；下拉里是默认值，保存只改名、不动类型"
        elseif t ~= "" then
            m_type = t
        end
        m_edit_open = true
    elseif id:match("^m_del_cat_sel") then
        local name = id:sub(14)
        if name == "" then return end
        local count, why = focusflow.accounting_category_record_count(name)
        if why ~= nil and why ~= "" then
            -- 不知道有几条就不许删：把"这一轮读不动"当成"0 条、放心删"，
            -- 等于对用户的账本许了一个我们并不知道的诺（见 del_ 那条同一个口径）。
            result_text = "没删分类：这一轮读不出 [" .. name .. "] 下有几条记录（"
                .. tostring(why) .. "），先刷新再试"
            return
        end
        if count == 0 then
            local ok, msg = focusflow.accounting_category_delete(name)
            result_text = (ok and ("分类 [" .. name .. "] 已删除（这一类下面没有记录）"))
                or ("删除失败：" .. tostring(msg))
            if ok then
                m_cat = ""
                local all = cats()
                if #all > 0 then m_cat = all[1] end
            end
            reset_stale_filters()
        else
            -- 有记录：先问这批账怎么处理，取消是默认结局
            pending_cat_del = { name = name, count = count }
            m_del_mode = "keep"
            m_del_target = ""
            result_text = ""
        end
    elseif id == "m_del_cat_cancel" then
        pending_cat_del = nil
        result_text = "已取消删除分类"
    elseif id == "m_del_cat_confirm" then
        local pending = pending_cat_del
        if pending == nil then
            result_text = "没有待确认的删除分类（刷新后再试）"
            return
        end
        local name = pending.name
        if m_del_mode == "move" and (m_del_target == "" or m_del_target == name) then
            result_text = "要「改到别的分类」得先在下拉里选一个目标分类（不能是它自己）"
            return
        end
        local ok, msg = focusflow.accounting_category_delete(name, m_del_mode, m_del_target)
        pending_cat_del = nil
        if ok then
            local went
            if m_del_mode == "unclassified" then
                went = pending.count .. " 条记录已改成未分类"
            elseif m_del_mode == "move" then
                went = pending.count .. " 条记录已改到分类 [" .. m_del_target .. "]（子分类已清空）"
            else
                went = pending.count .. " 条记录保留旧分类名（分类排行里还能看到，可筛出来改）"
            end
            result_text = "分类 [" .. name .. "] 已删除；" .. went
            m_cat = ""
            local all = cats()
            if #all > 0 then m_cat = all[1] end
            reset_stale_filters()
        else
            result_text = "删除失败：" .. tostring(msg)
        end
    elseif id:match("^m_edit_sub_sel") then
        local name = id:sub(15)
        if name == "" or m_cat == "" then return end
        m_sub_edit_old = name
        m_sub_name = name
        m_sub_edit_open = true
    elseif id:match("^m_del_sub_sel") then
        local name = id:sub(14)
        if name == "" or m_cat == "" then
            result_text = "请先在左侧分类列表点击选中一个分类"
        else
            local ok, msg = focusflow.accounting_subcategory_delete(m_cat, name)
            result_text = (ok and "子分类 [" .. name .. "] 已删除") or ("删除失败：" .. tostring(msg))
            if ok then m_sub_name = "" end
            reset_stale_filters()
        end
    elseif id == "m_save_edit_cat" then
        if m_edit_old == nil or m_edit_old == "" then return end
        -- 与「添加分类」那条同一个前置：先 trim、空名就地拦下。宿主 rename 也是 trim
        -- 之后才落库，而这里原先把 `m_cat` 设成**没 trim** 的那个串 —— 选中的分类于是
        -- 指向一条不存在的记录：右侧子分类静默变空，接着「添加子分类」报「分类不存在」。
        m_name = (m_name or ""):match("^%s*(.-)%s*$")
        if m_name == "" then
            result_text = "分类名不能是空的（也别只打空格）"
            return
        end
        -- 类型这一轮没读出来 ⇒ 第三个参数传空串，宿主那侧对空串的解释是"保持原类型"，
        -- 于是改名照常做，而那个我们并不知道的旧值不会被写进这个分类。
        local ctype = m_type_unknown and "" or m_type
        local ok, msg = focusflow.accounting_category_rename(m_edit_old, m_name, ctype)
        result_text = (ok and ("分类已更新为 [" .. m_name .. "]"
            .. (m_type_unknown and "（类型没动：这一轮没读出来）" or "")))
            or ("更新失败：" .. tostring(msg))
        m_edit_open = false; m_edit_old = ""; m_type_unknown = false
        if ok then m_cat = m_name; m_name = "" end
        reset_stale_filters()
    elseif id == "m_cancel_edit_cat" then
        m_edit_open = false; m_edit_old = ""; m_type_unknown = false
    elseif id == "m_add_sub" then
        if m_cat == "" then
            result_text = "请先在左侧分类列表点击选中一个分类"
        else
            local ok, msg = focusflow.accounting_subcategory_add(m_cat, m_sub_name)
            result_text = (ok and "子分类 [" .. m_sub_name .. "] 已添加到 [" .. m_cat .. "]") or ("添加失败：" .. tostring(msg))
            if ok then m_sub_name = "" end
        end
    elseif id == "m_save_edit_sub" then
        if m_cat == "" or m_sub_edit_old == nil or m_sub_edit_old == "" then return end
        local ok, msg = focusflow.accounting_subcategory_rename(m_cat, m_sub_edit_old, m_sub_name)
        result_text = (ok and "子分类已更新为 [" .. m_sub_name .. "]") or ("更新失败：" .. tostring(msg))
        m_sub_edit_open = false; m_sub_edit_old = ""
        if ok then m_sub_name = "" end
        reset_stale_filters()
    elseif id == "m_cancel_edit_sub" then
        m_sub_edit_open = false; m_sub_edit_old = ""
    elseif id == "clear_result" then
        result_text = ""
        result_title = "统计结果"
    end
end

-- 文本输入更新（宿主调用）
function set_field(field, value)
    -- 一改字段，上一轮"没保存"就不再代表当前这份草稿了：从弹窗正文里撤掉，
    -- 免得用户改完还看着旧原因以为没改上。
    if editing_id ~= nil and field:sub(1, 2) == "d_" then edit_msg = "" end
    if field == "d_type" then draft.type = value
    elseif field == "d_item" then draft.item = value
    elseif field == "d_store" then draft.store = value
    elseif field == "d_amount" then draft.amount = value
    elseif field == "d_category" then draft.category = value; draft.subcategory = ""
    elseif field == "d_subcategory" then draft.subcategory = value
    elseif field == "d_date" then draft.date = value
    elseif field == "d_note" then draft.note = value
    elseif field == "f_cat" then f_cat = value; f_sub = "全部"; page = 1
    elseif field == "f_sub" then f_sub = value; page = 1
    elseif field == "f_type" then f_type = value; page = 1
    elseif field == "f_sort" then f_sort = value; page = 1
    elseif field == "q_input" then q_input = value
    elseif field == "ov_cat" then
        -- 统计子页点了一行分类：回到记账页，并把它筛好（列表在那一页）。
        f_cat = value; f_sub = "全部"; page = 1
        stats_open = false
        list_msg = "已按分类「" .. value .. "」筛选（在统计子页点的那一行）"
    elseif field == "f_kw" then f_kw = value; page = 1
    elseif field == "f_from" or field == "f_to" then
        -- 认得出来就收成补零形态（与弹窗的 `kind="date"` 同一套口径）；
        -- 认不出来留着原样给用户改，视图上另有一行说明它没生效。
        local n = norm_date(value)
        if field == "f_from" then f_from = n or value
        else f_to = n or value end
        page = 1
    elseif field == "pl_cat" then
        -- 盈亏表点了一行：看这个分类的细分（同一个日期范围）
        pl_scope = value
        pl_msg = ""
    elseif field == "pl_from" then pl_from = value
    elseif field == "pl_to" then pl_to = value
    elseif field == "tpl_row" then tpl_sel = value
    elseif field == "tpl_name" then tpl_name = value
    elseif field == "tpl_syntax" then tpl_syntax = value
    elseif field == "bud_total" then bud_total_input = value
    elseif field == "bud_amount" then bud_amount = value
    elseif field == "bud_sel" then
        -- 点分类预算那一行：把已设的金额填进输入框，改起来只动一个数
        bud_sel = value
        bud_amount = budget.cats[value] ~= nil and fmt2(budget.cats[value]) or ""
    elseif field == "m_del_mode" then m_del_mode = value
    elseif field == "m_del_target" then m_del_target = value
    elseif field == "m_cat" then m_cat = value
    elseif field == "m_name" then m_name = value
    elseif field == "m_type" then
        m_type = value
        -- 用户在这个下拉里挑过一次，这一格就不再是"我们不知道的值"了：
        -- 保存要按他挑的写（不设这条，读不出来那一轮就永远改不了类型）
        m_type_unknown = false
    elseif field == "m_sub_name" then m_sub_name = value
    end
end

-- 构建下拉选项表：{ {value=.., label=..}, ... }（前面加一个"全部/无"项）
local function cat_opts_with(extra_label, extra_value)
    local opts = { { value = extra_value, label = extra_label } }
    for _, c in ipairs(cats()) do
        opts[#opts + 1] = { value = c, label = c }
    end
    return opts
end

local function sub_opts_with(extra_label, extra_value, cat)
    local opts = { { value = extra_value, label = extra_label } }
    local list = subs(cat)
    for _, s in ipairs(list) do
        opts[#opts + 1] = { value = s, label = s }
    end
    return opts
end

-- 筛选栏的分类下拉：在「全部」后面多一个「未分类」—— 它是最该被找出来补分类的那一批。
-- 表单里（新增/修改）不放这一项：那是"没有分类"，不是一个能选中的分类。
local function filter_cat_opts()
    local opts = { { value = "全部", label = "全部" }, { value = UNCLASSIFIED, label = UNCLASSIFIED } }
    for _, c in ipairs(cats()) do
        opts[#opts + 1] = { value = c, label = c }
    end
    return opts
end

-- 统计结果的弹窗（月度汇总 / 距今多久）。**每个自绘页都要把这一份放进 widgets**：
-- 原生端只扫 view.widgets（find_modal），漏一个就等于按钮按了没反应。
-- 盈亏与模板各自是一整页，不再走弹窗：一张五行表塞进弹窗会被挤成文字。
local function append_result_modals(add)
    add({
        type = "modal_form",
        id = "result_modal",
        title = result_title,
        content = result_text,
        submit = "clear_result",
        submit_text = "关闭",
        cancel = "clear_result",
        open = result_text ~= "",
    })
end

-- 统计子页：月度概览 + 近 12 个月趋势 + 本月分类排行。
-- 四样读数由宿主一次给齐（accounting::overview）；哪一段没读全就只藏那一段。
local function stats_view()
    local widgets = {}
    local function add(w) widgets[#widgets + 1] = w end
    local this_month = os.date("%Y-%m")

    add({ type = "heading",
          text = "统计月份 " .. stat_month .. (stat_month == this_month and "（本月）" or "（历史月份）") })
    add({
        type = "row",
        children = {
            { type = "button", id = "stat_prev", text = "‹ 上一月" },
            { type = "button", id = "stat_next", text = "下一月 ›" },
            { type = "button", id = "stat_today", text = "回到本月" },
            { type = "button", id = "close_stats", text = "← 返回记账" },
        },
    })

    local ov, gap = focusflow.accounting_overview(stat_month, STAT_MONTHS)
    if ov == nil then
        add({ type = "label", text = "这一份统计读不出来：" .. (gap ~= "" and gap or "记账库打不开") })
        return { title = "记账本 - 统计（" .. stat_month .. "）", widgets = widgets }
    end
    if gap ~= "" then
        add({ type = "label", text = "这份统计没读全：" .. gap })
    end
    local bad_total = ov_gap_has(gap, "本月合计没读全")
    local bad_max = ov_gap_has(gap, "最大一笔没读全")
    local bad_months = ov_gap_has(gap, "近 " .. STAT_MONTHS .. " 个月没读全")
    local bad_cats = ov_gap_has(gap, "分类排行没读全")

    local function kv(k, v) add({ type = "keyvalue", key = k, value = v }) end
    if bad_total then
        kv("本月支出", "读不出来")
        kv("本月收入", "读不出来")
        kv("本月结余", "读不出来")
        kv("记录数", "读不出来")
        kv("日均支出", "读不出来")
    else
        kv("本月支出", fmt2(ov.expense))
        kv("本月收入", fmt2(ov.income))
        kv("本月结余", fmt_net(ov.income - ov.expense))
        kv("记录数", tostring(ov.count))
        local days = tonumber(ov.days) or 0
        if days > 0 then
            kv("日均支出", fmt2(ov.expense / days) .. "（按已过 " .. days .. " 天）")
        else
            kv("日均支出", "—（这个月还没开始）")
        end
    end
    if bad_max then
        kv("最大一笔", "读不出来")
    elseif ov.max_item ~= nil then
        kv("最大一笔", ov.max_item .. " " .. fmt2(ov.max_amount) .. "（" .. ov.max_date .. "）")
    else
        kv("最大一笔", "这个月还没有支出")
    end

    add({ type = "separator" })
    add({ type = "heading", text = "近 " .. STAT_MONTHS .. " 个月支出（元）" })
    if bad_months then
        add({ type = "label",
              text = "趋势这次没读出来（原因见上面），不是这 " .. STAT_MONTHS .. " 个月没有支出" })
    else
        local labels, points = {}, {}
        for _, m in ipairs(ov.months or {}) do
            labels[#labels + 1] = tostring(m["ym"]):sub(3)
            -- 图表的 points 是整数：按元取整画柱，精确数在合计与分类表里
            points[#points + 1] = math.floor((tonumber(m["expense"]) or 0) + 0.5)
        end
        add({ type = "chart", kind = "bar", labels = labels, points = points })
    end

    add({ type = "separator" })
    add({ type = "heading", text = "本月分类排行（点一行回到列表并按该分类筛选）" })
    if bad_cats then
        add({ type = "label",
              text = "分类排行这次没读出来（原因见上面），不是这个月没有分类支出" })
    else
        local cat_rows, cat_ids = {}, {}
        local total_exp = tonumber(ov.expense) or 0
        for _, c in ipairs(ov.cats or {}) do
            if #cat_rows >= STAT_CAT_ROWS then break end
            local exp = tonumber(c["expense"]) or 0
            local share = total_exp > 0 and (exp / total_exp * 100) or 0
            cat_rows[#cat_rows + 1] = { c["category"], fmt2(exp), string.format("%.1f%%", share) }
            cat_ids[#cat_ids + 1] = c["category"]
        end
        if #cat_rows == 0 then
            add({ type = "label", text = "这个月还没有支出记录" })
        else
            add({
                type = "table",
                headers = { "分类", "支出", "占比" },
                rows = cat_rows,
                ids = cat_ids,
                onselect = "ov_cat",
            })
            local more = (ov.cats and #ov.cats or 0) - #cat_rows
            if more > 0 then
                add({ type = "label",
                      text = "只列支出前 " .. #cat_rows .. " 类（还有 " .. more .. " 类，见「分类盈亏」）" })
            end
        end
    end

    -- 预算进度：只比"设了预算"的那几项（总预算 + 分类预算）。
    -- 没读全时明说"这次不算"，不许把 0 当成"没花超"。
    if budget.total > 0 or next(budget.cats) ~= nil then
        add({ type = "separator" })
        add({ type = "heading", text = "预算（每月同一份，只算支出）" })
        if budget_gap ~= "" then
            add({ type = "label", text = "预算这一栏没读全：" .. budget_gap })
        end
        if budget.total > 0 then
            if bad_total then
                add({ type = "label", text = "本月支出读不出来，总预算这次不算" })
            else
                add({ type = "label", text = budget_progress_text(budget.total, ov.expense) })
            end
        end
        if bad_cats then
            add({ type = "label",
                  text = "分类排行这次没读全，分类预算这次不算（不是这个月没花）" })
        else
            local brows, bids = {}, {}
            for _, name in ipairs(budget_cat_names()) do
                local b = budget.cats[name]
                if b ~= nil then
                    local used = cat_spent(ov, name)
                    local left = b - used
                    brows[#brows + 1] = { name, fmt2(b), fmt2(used),
                        left < 0 and ("超 " .. fmt2(-left)) or fmt2(left) }
                    bids[#bids + 1] = name
                end
            end
            if #brows == 0 then
                add({ type = "label", text = "还没设分类预算（去「预算」里设）" })
            else
                add({ type = "table", headers = { "分类", "预算", "已用", "剩余" },
                      rows = brows, ids = bids })
            end
        end
    end

    add({ type = "separator" })
    add({
        type = "row",
        children = {
            { type = "button", id = "monthly_detail", text = "月度汇总" },
            { type = "button", id = "cat_profit", text = "盈亏表（可选时间范围）" },
            { type = "button", id = "open_budget", text = "预算" },
        },
    })
    append_result_modals(add)
    return { title = "记账本 - 统计（" .. stat_month .. "）", widgets = widgets }
end

-- 盈亏子页的"范围"这句话：两端都空 = 全时段（与改造前那张文字报表同一份数）
local function pl_range_text(from, to)
    if from == "" and to == "" then return "全部时间" end
    local a = from == "" and "（不限）" or from
    local b = to == "" and "（不限）" or to
    return a .. " ~ " .. b
end

-- 盈亏子页：日期范围 + 分类表（投入/赚取/净额/笔数），点一行看这个分类的细分。
-- 读数走宿主同一条口（`accounting_category_profit(from, to)` 与细分版）；
-- 没读全的那一轮不给合计、不说"没有记录"，只摆原因（与月度汇总同一套口径）。
local function profit_view()
    local widgets = {}
    local function add(w) widgets[#widgets + 1] = w end
    local from = norm_date(pl_from) or ""
    local to = norm_date(pl_to) or ""
    local scope = pl_scope
    local title = scope == "" and "记账本 - 盈亏表" or ("记账本 - 盈亏表（" .. scope .. "）")

    add({ type = "heading",
          text = scope == "" and "分类盈亏（投入 = 支出合计，赚取 = 收入合计）"
              or ("细分盈亏：" .. scope) })
    add({ type = "row", children = {
        { type = "button", id = "pl_range", text = "本月" },
        { type = "button", id = "pl_range_last", text = "上月" },
        { type = "button", id = "pl_range_30d", text = "近 30 天" },
        { type = "button", id = "pl_range_year", text = "今年" },
        { type = "button", id = "pl_range_all", text = "全部时间" },
    } })
    add({ type = "row", children = {
        { type = "textinput", field = "pl_from", label = "从", value = pl_from },
        { type = "textinput", field = "pl_to", label = "到", value = pl_to },
        { type = "button", id = "pl_close", text = "← 返回统计" },
        { type = "button", id = "pl_back", text = "← 全部分类" },
    } })
    add({ type = "label", text = "范围：" .. pl_range_text(from, to) })
    -- 与列表筛选同一条规矩：认不出来的日期要当场说"这一条没生效"，
    -- 否则用户以为筛过了，看到的其实是更大范围的一份数。
    for _, pair in ipairs({ { "从", pl_from }, { "到", pl_to } }) do
        if pair[2] ~= "" and not norm_date(pair[2]) then
            add({ type = "label", text = "日期「" .. pair[1] .. "」没生效：「" .. pair[2]
                .. "」不是能认的日期，写成 2026-09-01（个位数不用补零）或留空" })
        end
    end
    add({ type = "separator" })
    if pl_msg ~= "" then
        add({ type = "label", text = pl_msg })
    end

    local data, gap
    if scope == "" then
        data, gap = focusflow.accounting_category_profit(from, to)
    else
        data, gap = focusflow.accounting_subcategory_profit(scope, from, to)
    end
    data = data or {}
    if gap ~= nil and gap ~= "" then
        add({ type = "label", text = "这份数没读全：" .. tostring(gap) })
        add({ type = "label", text = "这一次不给合计、也不说「没有记录」：表先不摆，等下一次刷新" })
        return { title = title, widgets = widgets }
    end

    local total_inv, total_earn, total_cnt = 0, 0, 0
    for _, d in ipairs(data) do
        total_inv = total_inv + (tonumber(d["invested"]) or 0)
        total_earn = total_earn + (tonumber(d["earned"]) or 0)
        total_cnt = total_cnt + (tonumber(d["count"]) or 0)
    end
    local function kv(k, v) add({ type = "keyvalue", key = k, value = v }) end
    kv("总投入", fmt2(total_inv))
    kv("总赚取", fmt2(total_earn))
    kv("净额", fmt_net(total_earn - total_inv))
    kv("记录数", tostring(total_cnt))

    if #data == 0 then
        add({ type = "label", text = "这个范围里没有记录（换个更大的范围试试）" })
        return { title = title, widgets = widgets }
    end
    local rows, ids = {}, {}
    for _, d in ipairs(data) do
        local name = scope == "" and d["category"] or d["subcategory"]
        local inv = tonumber(d["invested"]) or 0
        local earn = tonumber(d["earned"]) or 0
        rows[#rows + 1] = { name, fmt2(inv), fmt2(earn), fmt_net(earn - inv),
            tostring(tonumber(d["count"]) or 0) }
        ids[#ids + 1] = name
    end
    add({
        type = "table",
        headers = scope == "" and { "分类", "投入", "赚取", "净额", "笔数" }
            or { "子分类", "投入", "赚取", "净额", "笔数" },
        rows = rows,
        ids = ids,
        onselect = scope == "" and "pl_cat" or nil,
    })
    if scope == "" then
        add({ type = "label", text = "点一行看这个分类的细分（同一个日期范围）" })
    end
    -- 插件表格最多画 50 行（原生端上限）：合计仍按全部行算，先说清只画前 50 行
    if #data > 50 then
        add({ type = "label", text = "超过 50 行，页面只画前 50 行；上面的合计仍按全部行算" })
    end
    return { title = title, widgets = widgets }
end

-- 模板子页：把"每个月都要记的那几笔"存成模板，点一行再按「记一笔」。
-- 模板存在插件自己的 state.json（见 `load_templates`）；这里只负责摆页面与动作。
local function templates_view()
    local widgets = {}
    local function add(w) widgets[#widgets + 1] = w end
    add({ type = "heading", text = "常用模板（点一行选中，再按「记一笔」）" })
    add({ type = "row", children = {
        { type = "button", id = "close_tpl", text = "← 返回记账" },
        { type = "button", id = "open_tpl_add", text = "＋ 存模板", modal = "tpl_add_modal" },
        { type = "button", id = "tpl_use", text = "记一笔", sel = true },
        { type = "button", id = "tpl_del_sel", text = "删除", sel = true },
    } })
    add({ type = "label", text = "存模板用与快速记账同一套写法：[+]<金额> <名称> [分类[/子分类]]；"
        .. "日期不存（每次记在今天），渠道沿用上次那个" })
    if tpl_gap ~= "" then
        add({ type = "label", text = "模板这一栏没读全：" .. tpl_gap })
    end
    if tpl_msg ~= "" then
        add({ type = "label", text = tpl_msg })
    end
    if #tpl_list == 0 then
        add({ type = "label",
              text = "还没有模板：点「＋ 存模板」，例如 模板名「午饭」、内容「25 午饭 食品饮料/午餐」" })
    else
        local rows, ids = {}, {}
        for i, t in ipairs(tpl_list) do
            rows[#rows + 1] = { t.name, t.type, fmt2(t.amount), t.item,
                t.cat == "" and "（无）" or t.cat, t.sub }
            ids[#ids + 1] = tostring(i)
        end
        add({ type = "table", headers = { "模板", "类型", "金额", "名称", "分类", "子分类" },
              rows = rows, ids = ids, onselect = "tpl_row" })
    end
    add({ type = "modal_form", id = "tpl_add_modal", title = "存为模板",
          submit = "tpl_add", submit_text = "保存",
          fields = {
              { kind = "text", field = "tpl_name", label = "模板名", value = tpl_name },
              { kind = "text", field = "tpl_syntax", label = "内容（同快速记账）", value = tpl_syntax },
          } })
    return { title = "记账本 - 模板", widgets = widgets }
end

-- 预算子页：总预算 + 每个分类的预算（每月同一份，只算支出），顺带摆本月的已用与剩余。
local function budget_view()
    local widgets = {}
    local function add(w) widgets[#widgets + 1] = w end
    local ym = os.date("%Y-%m")
    add({ type = "heading", text = "月度预算（每月同一份，只算支出）" })
    add({ type = "row", children = {
        { type = "button", id = "close_budget", text = "← 返回记账" },
    } })
    add({ type = "label", text = "总预算可以留空（= 不设）；分类预算是可选的，"
        .. "只有设了预算的分类才会在统计页里比一比。" })
    if budget_gap ~= "" then
        add({ type = "label", text = "预算这一栏没读全：" .. budget_gap })
    end
    if bud_msg ~= "" then
        add({ type = "label", text = bud_msg })
    end
    add({ type = "row", children = {
        { type = "textinput", field = "bud_total", label = "本月总预算（元）", value = bud_total_input },
        { type = "button", id = "bud_save_total", text = "保存总预算" },
    } })

    local ov, ov_gap = nil, ""
    if budget.total > 0 or next(budget.cats) ~= nil then
        ov, ov_gap = focusflow.accounting_overview(ym, 1)
        if ov == nil and (ov_gap == nil or ov_gap == "") then
            ov_gap = "记账库打不开"
        end
    end
    add({ type = "separator" })
    add({ type = "heading", text = "分类预算（点一行选中，再填金额）" })
    if ov_gap ~= "" then
        add({ type = "label", text = "本月已用这一列这次没读全：" .. ov_gap
            .. "。下面写「读不出来」的那一格不是 0" })
    end
    local brows, bids = {}, {}
    for _, name in ipairs(budget_cat_names()) do
        local b = budget.cats[name]
        local used = ov ~= nil and cat_spent(ov, name) or nil
        local used_txt = ov_gap ~= "" and "读不出来" or (used ~= nil and fmt2(used) or "—")
        local left_txt = "—"
        if b ~= nil then
            if ov_gap ~= "" then
                left_txt = "读不出来"
            elseif used ~= nil then
                local left = b - used
                left_txt = left < 0 and ("超 " .. fmt2(-left)) or fmt2(left)
            end
        end
        brows[#brows + 1] = { name, b ~= nil and fmt2(b) or "（未设）", used_txt, left_txt }
        bids[#bids + 1] = name
    end
    add({ type = "table", headers = { "分类", "预算", "本月已用", "剩余" },
          rows = brows, ids = bids, onselect = "bud_sel" })
    if bud_sel ~= "" then
        add({ type = "row", children = {
            { type = "textinput", field = "bud_amount",
              label = "[" .. bud_sel .. "] 的预算（元）", value = bud_amount },
            { type = "button", id = "bud_set", text = "设置" },
            { type = "button", id = "bud_clear", text = "清除" },
        } })
    else
        add({ type = "label", text = "点上面一行分类，才会出现填金额的那一栏" })
    end
    return { title = "记账本 - 预算", widgets = widgets }
end

function get_view()
    ensure_defaults()
    if pl_open then
        return profit_view()
    end
    if budget_open then
        return budget_view()
    end
    if stats_open then
        return stats_view()
    end
    if tpl_open then
        return templates_view()
    end
    -- 先按当前页查、再判断这一页还在不在：以前是"用**没夹过**的 page 查一次、
    -- 然后才 clamp_page"，所以外部改库/双开把记录删少之后，会有一帧
    -- "表格空着 + 第 3 / 3 页"，要等下一次 2 秒推送才自愈。
    -- 夹过之后重查一次（只在真的越界时发生，正常翻页一次查询就够）。
    local asked = page
    local records, total, gap = query_page()
    local pages = clamp_page(total)
    if page ~= asked then
        records, total, gap = query_page()
        pages = clamp_page(total)
    end

    local rows = {}
    local ids = {}
    for _, r in ipairs(records or {}) do
        rows[#rows + 1] = {
            r["date"], r["type"], r["item"], r["store"],
            string.format("%.2f", r["amount"]),
            r["category"], r["subcategory"], r["note"],
        }
        ids[#ids + 1] = tostring(r["id"])
    end

    -- 新增/编辑弹窗字段（共用草稿）
    local form_fields = {
        { kind = "select", field = "d_type", label = "类型", value = draft.type,
          options = { { value = "支出", label = "支出" }, { value = "收入", label = "收入" } } },
        { kind = "text", field = "d_item", label = "名称", value = draft.item },
        { kind = "text", field = "d_store", label = "渠道", value = draft.store },
        { kind = "text", field = "d_amount", label = "金额", value = draft.amount },
        { kind = "select", field = "d_category", label = "分类", value = draft.category,
          refresh = true, options = cat_opts_with("（无）", "") },
        { kind = "select", field = "d_subcategory", label = "子分类", value = draft.subcategory,
          options = sub_opts_with("（无）", "", draft.category) },
        { kind = "date", field = "d_date", label = "日期", value = draft.date },
        { kind = "text", field = "d_note", label = "备注", value = draft.note },
    }

    local widgets = {}
    local function add(w) widgets[#widgets + 1] = w end

    -- 操作栏：记录操作（基于选中行，可多选）。统计/盈亏搬进「统计」子页，
    -- 这一排不再跟八颗按钮挤在一起。
    add({
        type = "row",
        children = {
            { type = "button", id = "open_add", text = "＋ 添加记录", modal = "add_modal" },
            { type = "button", id = "edit_", text = "修改", sel = true },
            { type = "button", id = "del_", text = "删除", sel = true },
            { type = "button", id = "days_", text = "距今多久", sel = true },
            { type = "button", id = "open_stats", text = "统计" },
            { type = "button", id = "open_manage", text = "分类管理" },
        },
    })

    -- 新增记录弹窗
    add({
        type = "modal_form",
        id = "add_modal",
        title = "新增记录",
        submit = "add_record",
        submit_text = "保存",
        fields = form_fields,
    })

    -- 编辑记录弹窗（编辑动作后自动打开；取消会重置编辑状态）
    add({
        type = "modal_form",
        id = "edit_modal",
        title = edit_msg ~= "" and "修改记录（没保存）" or "修改记录",
        submit = "save_edit",
        submit_text = "保存",
        cancel = "cancel_edit",
        open = editing_id ~= nil,
        -- 失败时弹窗会留在屏上（`editing_id` 不清），原因必须写在弹窗**里面**：
        -- 只写页面上的 `list_msg` 会被这一层遮罩盖住。
        content = edit_msg,
        fields = form_fields,
    })

    add({ type = "separator" })

    -- 快速记账：一行搞定 "25 午饭 食品饮料/午餐"（+ 开头 = 收入）
    add({ type = "label", text = "快速记账：[+]<金额> <名称> [分类[/子分类]] [@日期] —— "
        .. "例如 25 午饭 食品饮料/午餐；加号开头表示收入；填完点「记一笔」" })
    add({
        type = "row",
        children = {
            { type = "textinput", field = "q_input", label = "快速记账", value = q_input },
            { type = "button", id = "q_save", text = "记一笔" },
            { type = "button", id = "open_tpl", text = "模板" },
            { type = "button", id = "open_budget", text = "预算" },
        },
    })

    -- 预算进度：只在设了总预算时才算（没设预算的用户一次查询都不多付）。
    -- 走 `accounting_filter_totals`（一条 SQL）而不是整份 overview：主页面只差一个本月支出。
    if budget.total > 0 then
        local bfrom, bto = month_bounds(os.date("%Y-%m"))
        local exp, _, _, b_gap = focusflow.accounting_filter_totals(
            { page = 1, size = 1, from = bfrom, to = bto })
        if b_gap ~= nil and b_gap ~= "" then
            add({ type = "label", text = "本月预算进度读不出来：" .. b_gap })
        else
            local over = exp > budget.total
            add({ type = "label",
                  text = "本月" .. budget_progress_text(budget.total, exp)
                      .. (over and "（点「预算」调整，或看分类预算）" or "") })
        end
    end

    add({ type = "separator" })

    -- 筛选栏：分类/子分类/类型/排序 + 关键词/日期 + 查询/重置 + 快捷区间
    local _, cat_gap = cats()
    add({
        type = "row",
        children = {
            { type = "select", field = "f_cat", label = "分类", value = f_cat, refresh = true,
              options = filter_cat_opts() },
            { type = "select", field = "f_sub", label = "子分类", value = f_sub, refresh = true,
              options = sub_opts_with("全部", "全部", f_cat) },
            { type = "select", field = "f_type", label = "类型", value = f_type, refresh = true,
              options = {
                  { value = "全部", label = "全部" },
                  { value = "支出", label = "支出" },
                  { value = "收入", label = "收入" },
              } },
            { type = "select", field = "f_sort", label = "排序", value = f_sort, refresh = true,
              options = {
                  { value = "date_desc", label = "日期 ↓" },
                  { value = "date_asc", label = "日期 ↑" },
                  { value = "amount_desc", label = "金额 ↓" },
                  { value = "amount_asc", label = "金额 ↑" },
              } },
        },
    })
    -- 下拉里没有的名字不等于分类被删了：这一头没读全时必须说出来，否则用户看到
    -- 一个变短的下拉，以为自己的分类没了（本文件另一处「reset_stale_filters」也照这条走）。
    if cat_gap ~= "" then
        add({ type = "label", text = "分类清单这次没读全：" .. cat_gap
            .. "。下拉里缺的名字不代表已被删除，筛选条件也按原样保留" })
    end
    add({
        type = "row",
        children = {
            { type = "textinput", field = "f_kw", label = "关键词", value = f_kw },
            { type = "textinput", field = "f_from", label = "从", value = f_from },
            { type = "textinput", field = "f_to", label = "到", value = f_to },
            { type = "button", id = "do_query", text = "查询" },
            { type = "button", id = "reset_query", text = "重置" },
        },
    })
    add({
        type = "row",
        children = {
            { type = "button", id = "range_month", text = "本月" },
            { type = "button", id = "range_last_month", text = "上月" },
            { type = "button", id = "range_7d", text = "近 7 天" },
            { type = "button", id = "range_30d", text = "近 30 天" },
            { type = "button", id = "range_year", text = "今年" },
            { type = "button", id = "range_all", text = "全部时间" },
        },
    })
    -- 日期是自由文本框：认不出来的写法必须点名说"这一条没生效"，
    -- 否则用户以为筛过了，看到的其实是全量（宿主那一头只会静默不筛）。
    for _, pair in ipairs({ { "从", f_from }, { "到", f_to } }) do
        if pair[2] ~= "" and not norm_date(pair[2]) then
            add({ type = "label", text = "日期筛选「" .. pair[1] .. "」没生效："
                .. "「" .. pair[2] .. "」不是能认的日期，写成 2026-09-01（年-月-日，个位数不用补零）或留空" })
        end
    end

    add({ type = "separator" })

    -- 记录列表（点击行选中，配合顶部 修改/删除/距今多久 按钮）
    add({ type = "heading", text = "收支记录（点击行选中；排序见上方筛选栏）" })
    if list_msg ~= "" then
        add({ type = "label", text = list_msg })
    end
    if gap ~= "" then
        -- 读不完整时不许再摆一张空表 + 「共 0 条」：那两句合起来就是一句
        -- 「你一条记录都没有」，而库里的记录一条都没少。
        add({ type = "label", text = "收支记录没读全：" .. gap })
    else
        -- 合计行：整批（不是这一页）。两个数与列表来自同一次筛选（宿主共用 WHERE）。
        local t_exp, t_inc, _, t_gap = filter_totals()
        if t_gap ~= nil and t_gap ~= "" then
            add({ type = "label", text = "合计读不出来：" .. t_gap })
        elseif total == 0 then
            add({ type = "label", text = "本筛选没有记录" })
        else
            add({ type = "label", text = string.format(
                "本筛选共 %d 条：支出 %s · 收入 %s · 净额 %s",
                total, fmt2(t_exp), fmt2(t_inc), fmt_net(t_inc - t_exp)) })
        end
        add({
            type = "table",
            headers = { "日期", "类型", "名称", "渠道", "金额", "分类", "子分类", "备注" },
            rows = rows,
            ids = ids,
        })
        add({
            type = "pager",
            page = page,
            pages = pages,
            total = total,
            prev = "page_prev",
            next = "page_next",
        })
    end

    -- 删除确认：destructive 动作先落这一层，取消是默认结局
    add({
        type = "modal_form",
        id = "del_modal",
        title = "确认删除",
        content = delete_modal_text(),
        submit = "del_confirm",
        submit_text = "删除",
        cancel = "del_cancel",
        open = pending_del ~= nil,
    })

    -- 统计结果弹窗（月度汇总/盈亏/距今多久）
    append_result_modals(add)

    -- ===== 分类管理子页面（对标主流记账 App：左分类列表 + 右子分类列表）=====
    if manage_open then
        local all_cats = cats()
        local all_subs, sub_gap = subs(m_cat)

        -- 分类表格（点击行选中，单选高亮）
        local cat_rows = {}
        local cat_ids = {}
        for _, c in ipairs(all_cats) do
            local t, why = focusflow.accounting_category_type(c)
            local tlabel
            if why ~= nil and why ~= "" then
                -- 读不出来时不许印成「双向」：那一格与"库里真没设类型"长得一模一样，
                -- 而用户会照着这个假读数去判断这个分类的钱算收入还是支出
                tlabel = "读不出来"
            else
                tlabel = t == "income" and "收入" or (t == "expense" and "支出" or "双向")
            end
            cat_rows[#cat_rows + 1] = { c, tlabel }
            cat_ids[#cat_ids + 1] = c
        end
        -- 子分类表格（属于选中分类）
        local sub_rows = {}
        local sub_ids = {}
        for _, s in ipairs(all_subs) do
            sub_rows[#sub_rows + 1] = { s }
            sub_ids[#sub_ids + 1] = s
        end

        -- 返回栏
        add({ type = "heading", text = "分类管理（点击左侧分类，右侧显示其子分类）" })
        add({
            type = "row",
            children = {
                { type = "button", id = "close_manage", text = "← 返回记账" },
                { type = "button", id = "m_add_cat", text = "＋ 添加分类", modal = "m_cat_modal" },
                { type = "button", id = "m_edit_cat_sel", text = "修改分类", sel = true, group = "mcat" },
                { type = "button", id = "m_del_cat_sel", text = "删除分类", sel = true, group = "mcat" },
                { type = "button", id = "m_add_sub", text = "＋ 添加子分类", modal = "m_sub_modal" },
                { type = "button", id = "m_edit_sub_sel", text = "修改子分类", sel = true, group = "msub" },
                { type = "button", id = "m_del_sub_sel", text = "删除子分类", sel = true, group = "msub" },
            },
        })

        add({
            type = "row",
            children = {
                { type = "heading", text = "分类列表" },
                { type = "heading", text = "子分类列表" },
            },
        })
        -- 双列表用两个表格并排（放在同一 row 中无法并排，用键值行+表格代替）
        add({
            type = "table",
            headers = { "分类", "类型" },
            rows = cat_rows,
            ids = cat_ids,
            group = "mcat",
            onselect = "m_cat",
        })
        add({
            type = "table",
            headers = { "子分类" },
            rows = sub_rows,
            ids = sub_ids,
            group = "msub",
        })
        if sub_gap ~= "" then
            -- 读不动的那一轮交回的是空清单：这一句要是照旧印「暂无子分类」，屏上就把
            -- 「没读到」说成了「这个分类没有」，而用户会照着这个假读数去重新一遍子分类。
            add({ type = "label", text = "（子分类这一栏这次没读全：" .. sub_gap
                .. "。表里缺的项不代表已被删除）" })
        elseif #all_subs == 0 and m_cat ~= "" then
            add({ type = "label", text = "（分类 [" .. m_cat .. "] 暂无子分类，点上方 ＋ 添加子分类）" })
        end

        -- 添加分类弹窗
        add({
            type = "modal_form",
            id = "m_cat_modal",
            title = "添加分类",
            submit = "m_add_cat",
            submit_text = "添加",
            fields = {
                { kind = "text", field = "m_name", label = "分类名", value = m_name },
                { kind = "select", field = "m_type", label = "类型", value = m_type,
                  options = {
                      { value = "expense", label = "支出" },
                      { value = "income", label = "收入" },
                      { value = "both", label = "双向" },
                  } },
            },
        })

        -- 删除分类的"这些记录怎么办"：只有该分类下**有记录**时才会打开
        local del_opts = { { value = "", label = "（选一个分类）" } }
        for _, c in ipairs(all_cats) do
            if pending_cat_del == nil or c ~= pending_cat_del.name then
                del_opts[#del_opts + 1] = { value = c, label = c }
            end
        end
        add({
            type = "modal_form",
            id = "m_cat_del_modal",
            title = pending_cat_del ~= nil
                and ("删除分类 [" .. pending_cat_del.name .. "]") or "删除分类",
            content = pending_cat_del ~= nil
                and ("这个分类下有 " .. pending_cat_del.count
                    .. " 条记录。删分类不会删这些账，但要先决定它们的分类怎么处理。") or "",
            submit = "m_del_cat_confirm",
            submit_text = "删除",
            cancel = "m_del_cat_cancel",
            open = pending_cat_del ~= nil,
            fields = {
                { kind = "select", field = "m_del_mode", label = "这些记录", value = m_del_mode,
                  options = {
                      { value = "keep", label = "保留旧分类名（只删分类）" },
                      { value = "unclassified", label = "改成未分类" },
                      { value = "move", label = "改到别的分类" },
                  } },
                { kind = "select", field = "m_del_target", label = "改到", value = m_del_target,
                  options = del_opts },
            },
        })

        -- 添加子分类弹窗
        add({
            type = "modal_form",
            id = "m_sub_modal",
            title = "添加子分类",
            submit = "m_add_sub",
            submit_text = "添加",
            fields = {
                { kind = "text", field = "m_sub_name", label = "子分类名", value = m_sub_name },
            },
        })

        -- 分类编辑小弹窗（选中后点"修改分类"）
        if m_edit_open then
            add({
                type = "modal_form",
                id = "m_edit_cat_modal",
                title = "修改分类",
                submit = "m_save_edit_cat",
                submit_text = "保存",
                cancel = "m_cancel_edit_cat",
                open = true,
                fields = {
                    { kind = "text", field = "m_name", label = "分类名", value = m_name },
                    { kind = "select", field = "m_type", label = "类型", value = m_type,
                      options = {
                          { value = "expense", label = "支出" },
                          { value = "income", label = "收入" },
                          { value = "both", label = "双向" },
                      } },
                },
            })
        end

        -- 子分类编辑小弹窗（选中后点"修改子分类"）
        if m_sub_edit_open then
            add({
                type = "modal_form",
                id = "m_edit_sub_modal",
                title = "修改子分类",
                submit = "m_save_edit_sub",
                submit_text = "保存",
                cancel = "m_cancel_edit_sub",
                open = true,
                fields = {
                    { kind = "text", field = "m_sub_name", label = "子分类名", value = m_sub_name },
                },
            })
        end

        return { title = "记账本 - 分类管理", widgets = widgets }
    end

    return { title = "记账本", widgets = widgets }
end
