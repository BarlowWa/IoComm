#!/usr/bin/env python3
"""AC-127① 输出结构体布局冻结基线 的生成器 / 校验器。

契约来源：docs/requirements.md AC-127①；docs/api/c-abi.md §2 末注。

作用：从 include/ 下的 C ABI 头文件按源码解析 10 个**输出结构体**的
「字段名 / 顺序 / 声明类型 / 数组维度」，生成并比对冻结基线：
    ci/abi-freeze-baseline.json

两个模式：
    python ci/freeze-baseline-gen.py --write   # 生成/重写基线（M0 首次落头文件时；基线变更=人工闸）
    python ci/freeze-baseline-gen.py           # 校验：当前头文件 vs 已提交基线（CI 默认）

退出码（校验模式）：
    0  当前头文件与基线一致
    1  发生漂移（字段名 / 顺序 / 类型 / 维度任一不同，或结构体增减）
    2  检查器自身失效（找不到头文件 / 10 个结构体缺一 / 解析出 0 字段）——不得当作通过

口径说明：
  - 冻结的是**输出结构体**（库写、调用方读）。新增字段必须体现为新的 *_v2 结构体；
    本脚本的 10 个结构体清单是 v1 冻结集合，不含 *_v2，也不含 iocomm_error（AC-127③ 豁免）。
  - 「宽度」以**声明类型**为准（指针宽度随架构，符号化记类型名，不写死 4/8）；
    标量固定宽度另记 width_bits（纯信息，不参与漂移判定，判定看 type 字符串）。
  - 字段顺序即声明顺序；多声明符（`uint64_t a, b;`）按出现顺序展开成多条。
  - 只在 Python 3.9+ 运行，无第三方依赖；stdout 钉 UTF-8（与 check-ac-e6.py 同口径）。
"""

from __future__ import annotations

import json
import re
import sys
from pathlib import Path
from typing import NoReturn

# 10 个输出结构体（顺序即 c-abi.md §2 末注 / §8 / §9.2 的权威列举顺序）。
FROZEN_STRUCTS = [
    "iocomm_message",
    "iocomm_peer_status",
    "iocomm_stats",
    "iocomm_monitor_stats",
    "iocomm_mon_record",
    "iocomm_node_info",
    "iocomm_endpoint_info",
    "iocomm_peer_info",
    "iocomm_discovery_event",
    "iocomm_audit_record",
]

FIXED_WIDTH_BITS = {
    "uint8_t": 8, "int8_t": 8,
    "uint16_t": 16, "int16_t": 16,
    "uint32_t": 32, "int32_t": 32,
    "uint64_t": 64, "int64_t": 64,
}

REPO = Path(__file__).resolve().parent.parent
HEADER = REPO / "include" / "iocomm" / "iocomm.h"
BASELINE = REPO / "ci" / "abi-freeze-baseline.json"


def die(msg: str) -> NoReturn:
    print(f"[freeze-baseline] 检查器失效：{msg}", file=sys.stderr)
    sys.exit(2)


def strip_comments(src: str) -> str:
    src = re.sub(r"/\*.*?\*/", "", src, flags=re.S)
    src = re.sub(r"//[^\n]*", "", src)
    return src


def extract_struct_body(src: str, name: str) -> str | None:
    """返回 struct <name> { ... } 的花括号内文本；两种写法都认：
       - `typedef struct NAME { ... } NAME;`
       - 先 `typedef struct NAME NAME;` 前向声明，再 `struct NAME { ... };`
    """
    # 找 `struct <name> {`，捕获到匹配的 `}`。
    m = re.search(r"\bstruct\s+" + re.escape(name) + r"\s*\{", src)
    if not m:
        return None
    start = m.end()  # 指向 '{' 之后
    depth = 1
    i = start
    while i < len(src) and depth > 0:
        if src[i] == "{":
            depth += 1
        elif src[i] == "}":
            depth -= 1
        i += 1
    if depth != 0:
        return None
    return src[start:i - 1]


# 第一段（含类型 + 首个声明符）的切分：末尾标识符(+可选[维度])是声明符，之前是类型。
_FIRST_DECL_RE = re.compile(
    r"^(?P<type>.*?)\b(?P<name>[A-Za-z_]\w*)\s*(?P<arr>\[\s*\d+\s*\])?\s*$",
    re.S,
)
# 后续纯声明符：name 或 name[维度]
_NEXT_DECL_RE = re.compile(r"^\s*(?P<name>[A-Za-z_]\w*)\s*(?P<arr>\[\s*\d+\s*\])?\s*$")


def parse_fields(body: str, struct: str) -> list[dict]:
    """按声明顺序解析字段；展开多声明符；记录 type / array。"""
    fields: list[dict] = []
    # 输出结构体内无嵌套花括号；按顶层 ';' 切分即可。
    for raw in body.split(";"):
        decl = raw.strip()
        if not decl:
            continue
        # 去掉可能的行内空白归一化
        decl = re.sub(r"\s+", " ", decl).strip()
        segs = decl.split(",")
        first = _FIRST_DECL_RE.match(segs[0])
        if not first or not first.group("name"):
            die(f"{struct}: 无法解析声明「{decl}」")
        ftype = first.group("type").strip()
        if not ftype:
            die(f"{struct}: 声明「{decl}」缺类型")
        fields.append(_mk_field(first.group("name"), ftype, first.group("arr")))
        for seg in segs[1:]:
            nxt = _NEXT_DECL_RE.match(seg)
            if not nxt:
                die(f"{struct}: 无法解析多声明符「{seg}」（在「{decl}」内）")
            fields.append(_mk_field(nxt.group("name"), ftype, nxt.group("arr")))
    return fields


def _mk_field(name: str, ftype: str, arr: str | None) -> dict:
    f: dict = {"name": name, "type": ftype}
    if arr:
        dim = int(re.search(r"\d+", arr).group(0))
        f["array"] = dim
    wb = FIXED_WIDTH_BITS.get(ftype)
    if wb is not None:
        f["width_bits"] = wb
    return f


def build_baseline(header_text: str) -> dict:
    src = strip_comments(header_text)
    structs: dict[str, dict] = {}
    for name in FROZEN_STRUCTS:
        body = extract_struct_body(src, name)
        if body is None:
            die(f"头文件中找不到结构体 struct {name}（10 个冻结结构体缺一即失效）")
        fields = parse_fields(body, name)
        if not fields:
            die(f"结构体 {name} 解析出 0 个字段（宁可红，不可静默绿）")
        structs[name] = {"fields": fields}

    mj = re.search(r"#define\s+ICOMM_ABI_MAJOR\s+(\d+)", src)
    mn = re.search(r"#define\s+ICOMM_ABI_MINOR\s+(\d+)", src)
    if not mj or not mn:
        die("头文件缺 ICOMM_ABI_MAJOR / ICOMM_ABI_MINOR 宏")

    return {
        "schema": "iocomm-abi-freeze/v1",
        "generated_by": "ci/freeze-baseline-gen.py",
        "note": (
            "AC-127① 输出结构体布局冻结基线。字段名/顺序/声明类型/数组维度冻结；"
            "宽度以声明类型为准（指针宽度随架构，符号化）。新增字段须走新的 *_v2 结构体，"
            "不得修改本清单内结构体。本文件的人工变更即 M0 发布前定型闸。"
        ),
        "abi_major": int(mj.group(1)),
        "abi_minor": int(mn.group(1)),
        "frozen_structs": FROZEN_STRUCTS,
        "structs": structs,
    }


def main(argv: list[str]) -> int:
    # stdout/stderr 钉 UTF-8（与 check-ac-e6.py 同口径）：Windows CI 默认 cp1252 下中文输出
    # 会抛 UnicodeEncodeError → 被误读成 exit 1（撞「漂移」码）。用窄写法，无 reconfigure 时跳过。
    for stream in (sys.stdout, sys.stderr):
        reconfig = getattr(stream, "reconfigure", None)
        if reconfig is not None:
            reconfig(encoding="utf-8")

    try:
        return _run(argv)
    except SystemExit:
        raise  # die() 走 exit 2，原样透出
    except Exception as e:  # 未预期的解析/IO 异常一律归「检查器失效」(2)，不得撞「漂移」(1) 或静默 0
        print(f"[freeze-baseline] 检查器失效：未预期异常 {type(e).__name__}: {e}", file=sys.stderr)
        return 2


def _run(argv: list[str]) -> int:
    write_mode = "--write" in argv
    if not HEADER.is_file():
        die(f"找不到头文件 {HEADER}")
    try:
        header_text = HEADER.read_text(encoding="utf-8")
    except UnicodeDecodeError as e:
        die(f"头文件不是合法 UTF-8：{e}")

    current = build_baseline(header_text)

    if write_mode:
        BASELINE.write_text(
            json.dumps(current, ensure_ascii=False, indent=2) + "\n",
            encoding="utf-8",
        )
        total = sum(len(s["fields"]) for s in current["structs"].values())
        print(
            f"[freeze-baseline] 已写入基线 {BASELINE.relative_to(REPO)}："
            f"{len(current['structs'])} 个结构体 / {total} 个字段"
        )
        return 0

    # 校验模式
    if not BASELINE.is_file():
        die(f"找不到基线文件 {BASELINE}（先跑 --write 生成并提交）")
    try:
        baseline = json.loads(BASELINE.read_text(encoding="utf-8"))
    except (UnicodeDecodeError, json.JSONDecodeError) as e:
        die(f"基线文件无法解析：{e}")

    drift = diff_baseline(baseline, current)
    if drift:
        print("[freeze-baseline] FAIL 输出结构体布局相对基线发生漂移：", file=sys.stderr)
        for line in drift:
            print(f"  - {line}", file=sys.stderr)
        print(
            "  冻结结构体不得改动；新增字段请引入 *_v2 结构体与对应入口（AC-127①）。",
            file=sys.stderr,
        )
        return 1

    total = sum(len(s["fields"]) for s in current["structs"].values())
    print(
        f"[freeze-baseline] OK {len(current['structs'])} 个冻结结构体 / {total} 个字段"
        " 与基线一致"
    )
    return 0


def diff_baseline(base: dict, cur: dict) -> list[str]:
    out: list[str] = []
    if base.get("abi_major") != cur.get("abi_major") or base.get("abi_minor") != cur.get("abi_minor"):
        out.append(
            f"ABI 版本变化 {base.get('abi_major')}.{base.get('abi_minor')} → "
            f"{cur.get('abi_major')}.{cur.get('abi_minor')}"
        )
    b_structs = base.get("structs", {})
    c_structs = cur.get("structs", {})
    for name in FROZEN_STRUCTS:
        if name not in b_structs:
            out.append(f"基线缺结构体 {name}（基线可能来自旧版本）")
            continue
        if name not in c_structs:
            out.append(f"当前头文件缺结构体 {name}")
            continue
        bf = b_structs[name]["fields"]
        cf = c_structs[name]["fields"]
        if len(bf) != len(cf):
            out.append(f"{name}: 字段数 {len(bf)} → {len(cf)}")
        for idx in range(min(len(bf), len(cf))):
            if bf[idx] != cf[idx]:
                out.append(
                    f"{name}[{idx}]: {json.dumps(bf[idx], ensure_ascii=False)} "
                    f"→ {json.dumps(cf[idx], ensure_ascii=False)}"
                )
    return out


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
