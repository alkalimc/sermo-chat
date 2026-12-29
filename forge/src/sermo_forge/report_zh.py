"""Chinese report labels for Forge. Source-specific vocabulary belongs to adapters."""

from __future__ import annotations

TEXT: dict[str, str] = {
    # ---- record kinds ----
    "record.choice": "分支选项",
    "record.lore": "设定条目",
    "record.letter": "信件",
    "record.term": "术语",
    "record.char_ref": "无独立页面的角色描述",
    "record.alias": "别名",
    # ---- guards ----
    "guard.G1": "计数：种子集漂移，以及产出与入库对账",
    "guard.G2": "构造：规则未覆盖的标记",
    "guard.G3": "空页：在范围内却没有产出",
    "guard.G4": "身份：页面到人的归并不变量",
    "guard.G5": "语料：切分覆盖、尺寸与冗余不变量",
    # ---- coverage ----
    "coverage.title": "# 归档内容清单 · {pack}",
    "coverage.intro": (
        "本文由 `forge build`（单独重建：`forge report coverage`）生成。它按**源站自己的目录**逐节列出"
        "「取了什么、没取什么、为什么」——只列取到的内容无法回答「是不是漏了」，"
        "而那是唯一真正会被问到的问题。"),
    "coverage.archive": "- 归档库：`{name}`",
    "coverage.synced": "- 最近一次同步：{at}",
    "coverage.versions": "- 解析器版本：{parser} · 适配包版本：{pack}",
    "coverage.pages": "- 已抓页面：{n:,}",
    "coverage.dispositions": "- 处置：已归档 {archived} 节 · 部分归档 {partial} 节 · 不归档 {excluded} 节",
    "coverage.sources": "## 1. 按源站目录",
    "coverage.sources_head": "源站板块|处置|单元数|理由",
    "coverage.records": "## 2. 归一产出",
    "coverage.records_head": "记录|含义|条数|字数",
    "coverage.identity": "## 3. 身份：页面不等于人",
    "coverage.identity_head": "项|数",
    "coverage.roster_pages": "名册页面",
    "coverage.persons": "实际人数",
    "coverage.form_kind": "形态 · {kind}",
    "coverage.multi_form": "拥有多个形态的人",
    "coverage.scenes": "## 4. 剧情分布",
    "coverage.scenes_head": "剧情类型|场景|台词",
    "coverage.uncategorised": "（未标注）",
    "coverage.voices": "## 5. 语音按触发情境（前 {n}）",
    "coverage.voices_head": "触发|条数",
    "coverage.guards": "## 6. 守卫",
    "coverage.guards_head": "守卫|高|低",
    "coverage.guards_note": (
        "任何高优先发现都会让发布闸门不通过。低优先项必须**逐条有归因**——"
        "没有归因的低优先计数是尚未被发现的高优先项。"),
    "coverage.recon": "## 7. 产出与入库对账",
    "coverage.recon_intro": (
        "产出条数与入库条数分别记录，两者之差必须能被「完全重复」解释，否则守卫 G1 报警。"),
    "coverage.recon_head": "记录|产出|入库|重复折叠",
    # ---- figures ----
    "figures.title": "# 实测数值",
    "figures.intro": (
        "本文由 `forge build`（单独重建：`forge report figures`）生成。**请勿手工编辑。**\n\n"
        "设计文档不写实测数字，只引用本表的**键名**。分界线是：\n"
        "设计说「应该是多少」，本表说「实际是多少」。「目标」列由工具逐项判定。"),
    "figures.fingerprint": "- 构建指纹：`{fingerprint}`",
    "figures.columns": "键|值|目标|含义",
    # ---- attribution ----
    "attribution.editor_unknown": "（见页面历史）",
    "attribution.history": "历史",
    "attribution.unset": "（待填）",
    "attribution.page_placeholder": "页面标题",
    # ---- inspect ----
    "inspect.header": "> 归档文本。源文 {chars:,} 字符，revid {revid}。",
    "inspect.header_note": "> 这是下游实际看到的内容：演出指令、排版、外语、现实考据均已剔除。",
    "inspect.form_of": "**形态页**：属于「{person}」，形态：{kind}。",
    "inspect.form_kind.mode": "模式（模式下的拷贝）",
    "inspect.forms": "**同一人的形态**：{forms}",
    "inspect.form_item": "{page}（{kind}）",
    "inspect.scene_meta": "**剧情类型** {category} · **分组** {group} · **脚本路径** `{source_ref}`",
    "inspect.scene_counts": "台词/旁白/字幕 {lines:,} 条，分支 {choices:,} 处。",
    "inspect.body": "## 正文",
    "inspect.choice": "{mark}{options}",
    "inspect.fields": "## 档案字段（来自结构化表，不解析信息框）",
    "inspect.dossier_body": "## 档案正文",
    "inspect.items": "## 相关文本",
    "inspect.memoir": "## {kind}引言",
    "inspect.voice_line": "**【{title}】** `{trigger}`{condition}",
    "inspect.voice_condition": "，{condition}",
    "inspect.lore": "## 设定条目（{n} 节）",
    "inspect.untitled": "（正文）",
    "inspect.letters": "## 信件（{n} 封）",
    "inspect.letter_meta": "*寄件人 {sender} · {date}*",
    "inspect.terms": "## 术语（{n} 条）",
    "inspect.term": "中文",
    "inspect.category": "分类",
    "inspect.char_refs": "## 剧情角色（抽样 {shown} / 全量 {total} 条）",
    "inspect.char_ref_title": "### {name}　*（{group}）*",
    "inspect.aliases": "## 别名（抽样 {shown} / 全量 {total} 条）",
    "inspect.aliases_note": (
        "> 本页产出的是**别名词典**而非语料单元：它服务查询归一"
        "（用户说真名也能找到人），也是零标注评测集的来源。"),
    "inspect.alias_head": "别名|指向",
    "inspect.findings": "## 守卫记录",
    "inspect.empty": "*（该页未产出任何记录——归因见守卫记录）*",
    # ---- samples ----
    "samples.title": "# 抽样",
    "samples.intro": (
        "本目录在每次 `forge build` 结束时重建（因而每次 `forge sync` 之后都有），"
        "`forge report samples` 可单独重建，**请勿手工编辑**。"
        "每页三份文件：抓取原文、结构化记录、下游看到的归档文本。抽样不含随机："
        "先列上次同步改动的每一页，再列每条路由的固定边界样本。"
        "守卫只抓得住响亮的失败；解析**悄悄错了**只能靠人对照着读出来，这里就是该读的那一份。"),
    "samples.status": "## 同步状态",
    "samples.sync": "- {kind}：{at} · 水位 {watermark} · 已抓页面 {pages:,}",
    "samples.sync.first": "首次同步",
    "samples.sync.full": "全量同步",
    "samples.sync.incremental": "增量同步",
    "samples.sync.none": "尚无同步记录",
    "samples.delta": "- 本次同步：改动 {changed:,} · 新增 {added:,} · 移除 {removed:,}",
    "samples.records_head": "记录|含义|条数|较上次同步",
    "samples.guards_head": "守卫|检查什么|高|低",
    "samples.quality": "## 格式化质量",
    "samples.quality_clean": "全部记录正文里未发现残留标记。",
    "samples.quality_head": "记录|残留|条数|示例",
    "samples.changes": "## 本次同步的改动",
    "samples.changes_none": "上次同步没有改动任何页面。",
    "samples.boundaries": "## 各路由边界样本",
    "samples.route": "### {route}",
    "samples.head": "页面|入选原因|文件",
    "samples.files": "[原文]({source}) · [记录]({records}) · [归档]({archived})",
    "samples.why.changed": "改动",
    "samples.why.added": "新增",
    "samples.why.removed": "移除（移除前的样子）",
    "samples.why.lost": "上次同步前有单元，现在没有",
    "samples.why.no_units": "不产出单元，不生成文件",
    "samples.why.first": "按标题第一页",
    "samples.why.largest": "源文最大",
    "samples.why.smallest": "源文最小（非空）",
    "samples.why.most_records": "产出记录最多",
    "samples.why.findings": "第一个有守卫记录的页",
    "samples.silent": "## 不抽样的页面",
    "samples.silent_note": "这些页面在档案里，但不产出单元，没有可读的成品；按原因列出，一行一页。",
    "samples.silent.roster": "### 离开名册（不是独立的人，档案保留、不产出单元）",
    "samples.silent.empty": "### 不产出单元：{reason}",
    "samples.silent.none": "### 不产出单元，无说明",
    "samples.why.kind": "第一个产出 `{kind}` 记录的页",
    "samples.why.alias": "产出别名的页面",
    "samples.why.multi_form": "第一个多形态的人",
    "inspect.body_elsewhere": "场景 `{scene}` 的正文见 `{source}`，只存一次。",
    "inspect.scene_source": "场景 `{scene}` 只存一次；正文读自 `{source}`。",
}
