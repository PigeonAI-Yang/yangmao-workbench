"""Matrix verdict gate (PR#11 格五, CTO 案卷定稿).

0.1.4 批次最大的流程教训:装机矩阵关门条件被越过一次——publish 在 A/B 两态
验收未签发的情况下跑完。本模块是编排器 publish 步的机械硬闸:matrix 验收
放行工件缺席即拒绝进入 publish,schema 从简(一个落账文件+编排器硬检查),
不许为此发明重型机制。

工件契约(runner inbox/<batch>/matrix-verdict.json):
  schema: "workbench.matrix-verdict.v1"
  batch: 批次号,必须与目标批次逐字一致
  verdict: "pass"(只放行 pass;fail/conditional/任何其他值一律拒)
  states: {"A": {...}, "B": {...}} 两态验收证据对象(存在性校验,不验内容)
  signed_off: 验收主持人标识字符串
  issued_at: ISO8601 时间戳

工件由 CTO 主持的矩阵验收落账到 runner 受控目录;编排器只读不验签——
目录的受控性(工作树之外、runner 私有)就是信任边界,与 intent 签发链同级。
"""
import json
import os
from pathlib import Path

from release_flow import require, Blocked

VERDICT_SCHEMA = "workbench.matrix-verdict.v1"


def verdict_path(runner_dir, batch):
    root = Path(runner_dir).resolve()
    path = (root / "inbox" / batch / "matrix-verdict.json").resolve()
    require(str(path).startswith(str(root)), "批次编号不得逃逸 runner_dir")
    return path


def require_matrix_verdict(runner_dir, batch, now=None):
    """publish 前置硬闸:矩阵验收放行工件必须在场且形状完整,缺一拒跑。

    返回工件内容(供回执落账);缺席/畸形/非 pass 一律 Blocked——
    矩阵不过不发布是硬性关门条件,机械依赖不依赖人工记得。
    """
    path = verdict_path(runner_dir, batch)
    require(path.is_file(),
            f"矩阵验收放行工件缺席({path.name}),publish 拒绝进入;先完成 A/B 两态装机矩阵验收")
    try:
        doc = json.loads(path.read_bytes())
    except (ValueError, OSError) as exc:
        raise Blocked(f"矩阵验收工件无法解析,拒绝进入 publish:{exc}")
    require(isinstance(doc, dict) and doc.get("schema") == VERDICT_SCHEMA,
            "矩阵验收工件 schema 必须是 workbench.matrix-verdict.v1")
    require(doc.get("batch") == batch,
            f"矩阵验收工件批次不符({doc.get('batch')} != {batch}),拒绝张冠李戴")
    require(doc.get("verdict") == "pass",
            f"矩阵验收 verdict={doc.get('verdict')},非 pass 一律拒绝进入 publish")
    states = doc.get("states")
    require(isinstance(states, dict) and states.get("A") and states.get("B"),
            "矩阵验收工件缺少 A/B 两态证据对象")
    require(isinstance(doc.get("signed_off"), str) and doc["signed_off"].strip(),
            "矩阵验收工件缺少验收主持人标识")
    require(isinstance(doc.get("issued_at"), str) and doc["issued_at"].strip(),
            "矩阵验收工件缺少签发时间")
    return doc
