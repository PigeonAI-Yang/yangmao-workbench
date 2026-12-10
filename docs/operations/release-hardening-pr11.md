# 发行流水线加固案卷（PR#11，CTO 案卷定稿七格）

本文档是 v0.1.4 发行事故的修复案卷。七格逐条对应 CTO 裁定（msg_ea40d43296b4 与
msg_703c5112c496 合并），实施与验证以 harness 为准，本文只记形状与归因边界。

## 格一：原子发布 PATCH 显式 tag_name

`GitHubReleasesOrigin.switch()` 的 PATCH 此前不传 `tag_name`。v0.1.4 事故实证：
draft 的 `tag_name` 元数据若被 untagged 占位替换（机理未完全归因，登记为开放疑点），
不带 `tag_name` 的发布会建出字面 `untagged-<hash>` 标签，发布后无任何补救环节。
修复：PATCH 显式带 `tag_name` 与 `target_commitish`（签发目标 main）；发布后回读
`tag_name` 非所求即如实中断；客户端 latest 重定向回读加 5×10 秒有限重试窗口
（公开传播有延迟，超时如实中断不猜）。harness T16 实证发布面无 untagged 结果。

## 格二：draft 候选不信 LIST 内嵌资产

v0.1.4  matcher 纸面必然命中而实际未接管半成品 474938610——新 matcher 在场
（reflog 实证），唯一候选解释是 LIST 端点内嵌资产的新鲜度窗口，但时序不可事后
重验，归因如实停在「未完全归因」。修复：`draft_candidates` 与 `dedupe_cleanup`
的 LIST 仅作 id 枚举，逐候选 `GET /releases/{id}` 取权威资产清单再判指纹；
每次匹配把全部候选 id/name/tag/assets 快照与逐格判定写进 `last_draft_selection`
回执（归因证据随批留痕，下一事故不必再猜）。harness T18 系列在 LIST 资产剥空的
最坏新鲜度下实证匹配成立。夹具镜像纪律：fixture_gh 的 LIST 一律剥空内嵌资产，
任何退回 LIST 内嵌资产的实现立即暴露。

## 格三：同 tag draft 优先续办接管

matcher 命中即接管续办、绝不重复铸稿——harness T17a 实证同名再铸返回同一 id、
服务端不产生新草稿。删除路径只在一处：`dedupe_cleanup` 发布完成后按字节血统
核验（Setup digest 对签发清单+指纹两件对已发布件）三守卫清理，发布前一律只选
不删。手工 GitHub 操作归零的纪律不变；确须删除的形状（血统核验流水线自有路径）
已由 dedupe_cleanup 承担，本格无新增删除通道。

## 格四：untagged 占位替换防御

draft 创建后即刻回读权威快照，`tag_name` 非所求即如实中断，绝不带病前进——
带病前进的终点是 v0.1.4：资产传进一个发布不出正确 tag 的草稿。机理未归因，
防御不依赖时序假设：夹具用环境旋钮在最坏情况下建模，harness T17b 实证中断。

## 格五：编排器矩阵 HALT 硬闸

0.1.4 批次最大的流程教训：装机矩阵关门条件被越过一次，`publish` 在 A/B 两态
验收未签发下跑完。修复：`packaging/matrix_verdict.py` 提供机械硬闸
`require_matrix_verdict(runner_dir, batch)`——runner `inbox/<batch>/matrix-verdict.json`
放行工件（schema `workbench.matrix-verdict.v1`，verdict=pass，A/B 两态证据对象、
验收主持人、签发时间齐全）缺席或畸形即拒绝进入 publish。schema 从简，一个落账
文件+编排器硬检查；工件由 CTO 主持的矩阵验收落账到 runner 受控目录，目录的
受控性即信任边界。runner 侧编排器接线属 packaging-runner 运维域，随批次留痕；
本仓交付内核模块与 harness（M1-M5）。

## 格六：第十二缺陷增补语义

display/平台面三键（github_release/push_release_docs/merge_release_docs）允许
同批次号增补重登记：不可变字段（id/pr/accepted_head/kind/note/snapshot/expires_at
与已有键值）逐字一致校验，仅新增键放行；其余字段漂移照旧拒绝。核心授权
（merge/package/publish）的新增不属于增补——缺核心授权的批次只能换号重登记，
防增补通道被滥用扩大核心授权面。鸡生蛋边界如实记账：导出器从冻结快照执行，
本修复从修复合入后的下一个快照起的批次生效；修复合入前已冻结的旧快照批次
不受用（0.1.4 的 display 缺口按 CTO 裁决接受为文档滞后遗留，不补不绕）。
首次登记的完整 record 随签发快照落盘 `export-record-content.json`——它是增补
比对的唯一权威旧本，不靠 registry 侧重读（重登记后 registry 已是新本）。
harness T7 系列实证增补重签、幂等、签名验证与核心键拒增。

## 格七：matcher 时序疑点（开放，不结）

474971954 created 17:30:26Z 早于 publish 段起跑、日志断片——谁创建了它未归因。
格二回执证据网（逐候选快照随批留痕）落地后若重现可捕；本格不关闭，不编造闭环。
