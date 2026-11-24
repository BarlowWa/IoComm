#!/usr/bin/env python3
"""AC-E6：每个 P0 的 FR 至少对应一条 AC。

判据来源：docs/requirements.md §5.3 的 AC-E6 行（口径定稿于 2026-11-19）。

覆盖关系从三张验收表里取：
  §5.1 功能验收 —— 第 4 列「覆盖」
  §5.2 平台验收 / §5.3 工程验收 —— 判定单元格里的「覆盖 FR-x.y」括注

被 ci/ac-e6-exceptions.txt 显式登记为「实现约束」的 P0 FR 视为通过。

退出码：
  0  全部 P0 FR 有覆盖或被豁免
  1  存在无覆盖的 P0 FR，或豁免清单里有无法解析的行
  2  文档结构无法解析（找不到表头 / FR 数为 0），检查器自身失效

本检查器只读、不修改任何文件。
"""

from __future__ import annotations

import argparse
import re
import sys
from pathlib import Path

# 本文件位于 <repo>/ci/，默认仓库根为上一级。
# 用 resolve() 跟随符号链接：若仓库或 ci/ 被软链引用，仍能定位到真实的 docs/ 与豁免清单。
REPO_ROOT = Path(__file__).resolve().parent.parent
DEFAULT_REQUIREMENTS = REPO_ROOT / "docs" / "requirements.md"
DEFAULT_EXCEPTIONS = REPO_ROOT / "ci" / "ac-e6-exceptions.txt"


class StructureError(Exception):
    """输入结构无法解析 —— 一律退出码 2，不得当作「需求缺失」或「检查通过」。

    2026-11-24 引入（N-70 复查的 F-01 / F-02）：
      - F-01：某行单元格数与表头不符时，旧版按 `cells[-1]` 取优先级，多出的一列会把
        P0 行**静默降级**、该 FR 从检查视野消失，CI 仍报绿（实测「OK 74 个 P0 FR」，少一条无人发现）。
      - F-02：豁免清单不是合法 UTF-8 时 `read_text` 抛未捕获的 `UnicodeDecodeError`，
        退出码 1，与「发现无覆盖的 FR」撞码。
    """

FR_RE = re.compile(r"^FR-(\d+)\.(\d+)([a-z]?)$")
FR_IN_TEXT_RE = re.compile(r"\bFR-\d+\.\d+[a-z]?\b")
# 「覆盖 FR-x.y」但**排除**「不覆盖 FR-x.y」这类否定写法——否则一句「这里不覆盖 FR-7.2」
# 反而会被当成覆盖声明，检查器比自己声称的更宽。
#
# ⚠️ 这是**前缀黑名单**，不是穷举：`不` / `未` 被挡住，但「无覆盖 FR-7.2」「不是覆盖 FR-7.2」
# 仍会被当成覆盖声明。根治的做法是白名单（「覆盖」前只允许行首 / 标点 / 空白 / 括号），
# 注意不能写成固定宽度的后顾 `(?<=^|[…])`——Python re 会抛
# `look-behind requires fixed-width pattern`；要写成 `(?:^|(?<=[…] ))覆盖…`。
# 代价是中文正文里「…，覆盖 FR-x.y」这类写法要逐个兼容。当前依赖一条**不成文约定**：
# 判定列不出现否定式覆盖表述（现文档中「覆盖 FR-」只有 AC-P5 一处，故未触发）。
# 实测覆盖面与取舍记在 ci/README.md「否定式的实际覆盖面」一节。
COVER_ANNOTATION_RE = re.compile(r"(?<![不未])覆盖\s*(FR-\d+\.\d+[a-z]?)")


def _force_utf8_stdio() -> None:
    """把 stdout / stderr 钉到 UTF-8。

    不加这个，在 `LANG=C` 的 Linux CI 上打印中文会抛 UnicodeEncodeError——
    而 Python 的未捕获异常退出码是 1，与「发现无覆盖的 FR」**撞码**，
    CI 会把检查器自身崩溃误报成「需求缺 AC」。宁可输出成 UTF-8 字节，
    也不要把两种完全不同的失败混为一谈。
    """
    for stream in (sys.stdout, sys.stderr):
        reconfigure = getattr(stream, "reconfigure", None)
        if reconfigure is not None:
            reconfigure(encoding="utf-8", errors="replace")


_force_utf8_stdio()

# 优先级单元格里 P0 可能写成 `P0`、`**P0**`、`P0（说明）`、`**P0**（预算）/ arena 部分 P1` 等形态。
# 只认 `startswith("P0")` 会漏掉加粗形态——那会让一条真正 P0 的需求**静默地**不被检查，
# 正是本脚本要防的那类漏检。故先剥掉强调符号再判前缀。
LEADING_EMPHASIS = re.compile(r"^[*`_\s]+")


def _is_p0(priority: str) -> bool:
    return bool(re.match(r"P0(?![0-9])", LEADING_EMPHASIS.sub("", priority)))


# FR 表优先级列允许的形态：`P<数字>`（P0 / P1 / P2 …）或 `v<数字>.<数字>`（v1.1 / v2.0 …），
# 可带括注与强调符号。**刻意不写死 `P0|P1|v1.1`**——新增优先级档位（如 P2 / v1.2）是合法的文档演进，
# 不该让检查器失效。反过来，不像优先级的值（如「见 §9」）说明**列取错了**（行被多加一列，
# `cells[-1]` 落到别的单元格），宁可退出码 2 也不当作「非 P0」静默放过。
PRIORITY_RE = re.compile(r"(?:P[0-9]+(?![0-9.])|v[0-9]+\.[0-9]+)")

# 需要做「行宽 = 表头宽」校验的表：§2 的 FR 表与 §5 的验收表。
# 其他表（后端选择、里程碑等）不参与解析，行宽不同不算错误。
STRICT_SECTIONS = ("2. ", "5. ")

# §5.1 里 v1.1 验收项在行尾多写一格「〔v1.1〕」，而表头只有 4 列（编号 / 验收项 / 判定 / 覆盖）。
# 它是**版本标注**而不是数据列：在所有使用它的 22 行上形态一致，且从不影响「覆盖」列的列位。
# 校验前剥掉这类行尾标注格；**只剥一格且必须完全匹配**，别的一律按行宽错误处理——
# 放宽到「任意多出来的格」就等于把 F-01 的漏洞再开回来。
VERSION_MARK_RE = re.compile(r"^〔[^|]*〕$")

HEADER_FIRST_CELL = "编号"


def normalize_cells(h2: str, header: list[str], cells: list[str]) -> list[str]:
    """返回**供全部解析使用**的单元格列表：剥掉（至多一格）行尾版本标注。

    只在严格表（§2 / §5 且首列为「编号」）上剥。**调用方必须用返回值**——
    2026-11-24 审查（F-01 修复不完整）：只在行宽校验里剥、`collect()` 仍拿原始 `cells[-1]`，
    则 `| FR-x.y | … | P0 | 〔x〕 |` 这类行会把优先级挤到标注格、P0 再次静默消失。
    """
    if not header or header[0].strip("*` ") != HEADER_FIRST_CELL or not h2.startswith(STRICT_SECTIONS):
        return cells
    if len(cells) == len(header) + 1 and VERSION_MARK_RE.match(cells[-1]):
        return cells[:-1]
    return cells


def check_table_shape(h2: str, header: list[str], cells: list[str]) -> None:
    """行宽与优先级形态校验（F-01 的修复点）。"""
    if not header or header[0].strip("*` ") != HEADER_FIRST_CELL or not h2.startswith(STRICT_SECTIONS):
        return
    cells = normalize_cells(h2, header, cells)
    if len(cells) != len(header):
        first = cells[0] if cells else "（空行）"
        raise StructureError(
            f"表 [{h2}] 的行 `{first}` 有 {len(cells)} 格，表头有 {len(header)} 格 —— "
            "按列位取值的解析会错位（优先级 / 覆盖列可能取到别的单元格），拒绝判绿"
        )
    item = cells[0].strip("*` ")
    if FR_RE.match(item):
        priority = cells[-1]
        if not PRIORITY_RE.match(LEADING_EMPHASIS.sub("", priority)):
            raise StructureError(
                f"FR 表 [{h2}] 的 {item} 优先级单元格无法识别：`{priority}` —— "
                "列位可能已错位（期望 P0 / P1 / v1.1 开头），拒绝判绿"
            )


def split_row(line: str) -> list[str]:
    """按未转义的 `|` 切分表格行。

    单元格正文里可能出现 `\\|`（如 `grep -n "node_id\\|runtime_config"`），
    直接 str.split('|') 会把一格切成两格，导致覆盖列取错位置。
    """
    body = line.strip()
    if body.startswith("|"):
        body = body[1:]
    if body.endswith("|"):
        body = body[:-1]

    cells: list[str] = []
    buf: list[str] = []
    i = 0
    while i < len(body):
        ch = body[i]
        if ch == "\\" and i + 1 < len(body) and body[i + 1] == "|":
            buf.append("\\|")
            i += 2
            continue
        if ch == "|":
            cells.append("".join(buf).strip())
            buf = []
            i += 1
            continue
        buf.append(ch)
        i += 1
    cells.append("".join(buf).strip())
    return cells


def is_separator(line: str) -> bool:
    return bool(re.fullmatch(r"\|[\s:|-]+\|", line.strip()))


def is_row(line: str) -> bool:
    return line.lstrip().startswith("|")


def iter_sections(lines: list[str]):
    """产出 (level2_heading, table_header_cells, row_cells)。"""
    h2 = ""
    i = 0
    while i < len(lines):
        line = lines[i]
        if line.startswith("## "):
            h2 = line[3:].strip()

        if is_row(line) and i + 1 < len(lines) and is_separator(lines[i + 1]):
            header = split_row(line)
            j = i + 2
            while j < len(lines) and is_row(lines[j]):
                yield h2, header, split_row(lines[j])
                j += 1
            i = j
            continue
        i += 1


def collect(lines: list[str]) -> tuple[dict[str, str], dict[str, list[str]]]:
    """返回 (P0 FR -> 优先级单元格, FR -> 覆盖它的验证项编号列表)。"""
    p0: dict[str, str] = {}
    covered: dict[str, list[str]] = {}

    for h2, header, cells in iter_sections(lines):
        # 先归一化：剥掉行尾版本标注（若有）。**后续所有取值都用归一化后的 cells**，
        # 否则 `| FR-x.y | … | P0 | 〔x〕 |` 会让 `cells[-1]` 取到标注格、P0 静默消失。
        cells = normalize_cells(h2, header, cells)
        if not cells or not cells[0]:
            continue
        # 再做结构校验：行宽错位会让下面按列位取的值全部失真（F-01）。
        check_table_shape(h2, header, cells)
        item = cells[0].strip("*` ")

        # FR 表：编号 | 需求 | 优先级
        if FR_RE.match(item):
            priority = cells[-1]
            if _is_p0(priority):
                p0[item] = priority
            continue

        if not h2.startswith("5. 验收标准"):
            continue

        # 验收表：§5.1 有独立的「覆盖」列，整格都算覆盖声明；
        # §5.2 / §5.3 只有三列，覆盖关系写成判定里的「覆盖 FR-x.y」括注。
        #
        # 两种口径必须分开：若在不带覆盖列的表格上也套用 FR_IN_TEXT_RE（匹配任意 FR 提及），
        # 判定格里任何一句「参见 FR-3.8」都会被当成覆盖声明，检查器就比文档承诺的更宽，
        # 该报的缺口会被静默放行。
        if "覆盖" in header:
            idx = header.index("覆盖")
            mentions = FR_IN_TEXT_RE.findall(cells[idx] if idx < len(cells) else "")
        else:
            for name in ("判定", "结果"):
                if name in header:
                    idx = header.index(name)
                    if idx < len(cells):
                        mentions = COVER_ANNOTATION_RE.findall(cells[idx])
                    break
            else:
                mentions = []

        for fr in mentions:
            covered.setdefault(fr, []).append(item)

    return p0, covered


def load_exceptions(path: Path) -> dict[str, str]:
    """豁免清单：每行 `FR-x.y  # 理由` 或 `FR-x.y`。返回 id -> 理由。

    非 UTF-8 → StructureError（退出码 2）。这是 F-02：此前未捕获的 UnicodeDecodeError
    以**退出码 1** 结束，与「发现无覆盖的 FR」撞码，CI 会把检查器崩溃误报成需求缺 AC。
    """
    if not path.exists():
        return {}
    try:
        text = path.read_text(encoding="utf-8-sig")  # utf-8-sig: 兼容带 BOM 的清单（Windows 编辑器常见）
    except OSError as exc:
        raise StructureError(f"无法读取豁免清单 {path}: {exc}") from exc
    except UnicodeDecodeError as exc:
        raise StructureError(f"豁免清单 {path} 不是合法的 UTF-8：{exc}") from exc
    out: dict[str, str] = {}
    for raw in text.splitlines():
        line = raw.split("#", 1)[0].strip()
        if not line:
            continue
        out[line] = raw.split("#", 1)[1].strip() if "#" in raw else ""
    return out


def main() -> int:
    ap = argparse.ArgumentParser(description="AC-E6: 每个 P0 的 FR 至少对应一条 AC")
    ap.add_argument("--requirements", type=Path, default=DEFAULT_REQUIREMENTS)
    ap.add_argument("--exceptions", type=Path, default=DEFAULT_EXCEPTIONS)
    ap.add_argument("-v", "--verbose", action="store_true", help="逐条列出 P0 FR 的判定")
    args = ap.parse_args()

    # 输入侧与结构侧的所有「检查器失效」路径统一收敛到退出码 2（F-01 / F-02）。
    try:
        text = args.requirements.read_text(encoding="utf-8-sig")  # utf-8-sig: BOM 会让首个 ## 标题前缀失配、整表校验静默跳过
    except OSError as exc:
        print(f"[AC-E6] 无法读取 {args.requirements}: {exc}", file=sys.stderr)
        return 2
    except UnicodeDecodeError as exc:
        print(
            f"[AC-E6] {args.requirements} 不是合法的 UTF-8：{exc}\n"
            "        （检查器失效，不是需求缺失）",
            file=sys.stderr,
        )
        return 2

    try:
        p0, covered = collect(text.splitlines())
        exceptions = load_exceptions(args.exceptions)
    except StructureError as exc:
        print(f"[AC-E6] 文档结构无法解析：{exc}\n        （检查器失效，不是需求缺失）", file=sys.stderr)
        return 2

    if not p0:
        print("[AC-E6] 未解析到任何 P0 FR —— 文档结构或检查器假设已失效", file=sys.stderr)
        return 2

    # 豁免清单里指向不存在 FR 的条目：算错误，避免拼错一个 id 就悄悄豁免了别的东西。
    unknown = sorted(f for f in exceptions if f not in p0)
    missing = sorted(f for f in p0 if f not in covered and f not in exceptions)

    if args.verbose:
        for fr in sorted(p0):
            if fr in exceptions:
                verdict = "豁免"
            elif fr in covered:
                verdict = "覆盖  " + " / ".join(sorted(set(covered[fr])))
            else:
                verdict = "缺失"
            print(f"  {verdict:<28} {fr}")

    total = len(p0)
    if missing or unknown:
        for fr in missing:
            print(f"[AC-E6] FAIL {fr} 是 P0，但没有对应的 AC，且未在豁免清单登记")
        for fr in unknown:
            print(f"[AC-E6] FAIL 豁免清单里的 {fr} 不是 P0 FR（拼写错误或已删除？）")
        print(f"\n[AC-E6] {total} 个 P0 FR，{len(missing)} 个无覆盖，{len(unknown)} 个无效豁免")
        return 1

    note = f"，{len(exceptions)} 个豁免" if exceptions else ""
    print(f"[AC-E6] OK  {total} 个 P0 FR 全部有覆盖{note}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
