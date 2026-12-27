"""One validated dataset feeds CSV, Markdown, HTML and a single-page PDF."""

import csv
import json
import math
import sys
from collections import defaultdict
from html import escape
from pathlib import Path
from statistics import geometric_mean, median

CASES = {
    "tiny": "C · 1 файл",
    "c": "C · 13 файлов",
    "cpp": "C++ · 7 файлов",
    "scale": "C · 64 файла",
    "native": "Своя библиотека",
    "workspace": "Workspace · 2 либы + bin",
    "cmake": "Библиотека CMake",
    "pkg": "zlib · pkg-config",
    "static": "Локальная .a",
    "shared": "Локальная .so",
    "lua": "Real · Lua 5.4.7 CLI",
    "sqlite": "Real · SQLite 3 CLI",
    "zstd": "Real · Zstandard 1.5.7 CLI",
    "fmt": "Real · fmt 11.1.4 (CMake)",
}
STEPS = {
    "clean": (
        "Первая сборка",
        "Новый каталог. Время конфигурации генераторов включено.",
    ),
    "rebuild": (
        "Полная пересборка",
        "Объекты, собранные архивы и приложение удалены. Конфигурация сохранена.",
    ),
    "noop": ("Без изменений", "Первый повтор сразу после успешной сборки."),
    "source": ("Правка main", "Изменено выражение в main.c или main.cpp."),
    "header": (
        "Общий заголовок",
        "Изменена константа в common.h, который подключают все файлы приложения.",
    ),
    "library": (
        "Правка библиотеки",
        "Изменена реализация функции в одном исходном файле библиотеки.",
    ),
    "dep_header": (
        "Заголовок библиотеки",
        "Изменена константа в публичном заголовке зависимости (api.h / math_api.h).",
    ),
}
NAMES = {
    "make": "GNU Make",
    "ninja": "Ninja",
    "cmake": "CMake + Ninja",
    "meson": "Meson + Ninja",
}


def _safe_print(text):
    try:
        print(text)
    except UnicodeEncodeError:
        enc = sys.stdout.encoding or "ascii"
        print(text.encode(enc, errors="replace").decode(enc))


def read_run_with_artifacts(out):
    info = json.loads((out / "environment.json").read_text(encoding="utf-8"))
    if not info["complete"]:
        raise ValueError("Incomplete benchmark")
    expected = {(c, s, t) for c, s in info["tests"] for t in info["tools"]}
    if info["steady"]:
        expected.update(
            (c, step, t)
            for c, s in info["tests"]
            if s == "noop"
            for t in info["builds"]
            for step in ("noop2", "noop3")
        )
    samples = defaultdict(dict)
    outputs = defaultdict(set)
    bin_sizes = defaultdict(dict)
    run_times = defaultdict(dict)
    with (out / "raw.csv").open(encoding="utf-8", newline="") as f:
        for row in csv.DictReader(f):
            k = row["case"], row["step"], row["tool"]
            i = int(row["round"])
            value = float(row["ms"])
            if (
                k not in expected
                or i in samples[k]
                or not 1 <= i <= info["rounds"]
                or not math.isfinite(value)
                or value <= 0
            ):
                raise ValueError(f"Invalid measurement: {row}")
            samples[k][i] = value
            outputs[k[:2]].add(row["output"])
            raw_bytes = (row.get("binary_bytes") or "").strip()
            if raw_bytes:
                sz = int(raw_bytes)
                if sz > 0:
                    bin_sizes[(row["case"], row["tool"])][i] = sz
            raw_run = (row.get("run_ms") or "").strip()
            if raw_run:
                rm = float(raw_run)
                if math.isfinite(rm) and rm > 0:
                    run_times[(row["case"], row["tool"])][i] = rm
    if (
        set(samples) != expected
        or any(len(v) != info["rounds"] for v in samples.values())
        or any(len(v) != 1 for v in outputs.values())
    ):
        raise ValueError("Missing or inconsistent results")
    return (
        info,
        {k: list(v.values()) for k, v in samples.items()},
        {k: list(v.values()) for k, v in bin_sizes.items()},
        {k: list(v.values()) for k, v in run_times.items()},
    )


def read_run(out):
    info, samples, _, _ = read_run_with_artifacts(out)
    return info, samples


def aggregate(info, samples):
    med = {k: median(v) for k, v in samples.items()}
    tools = info["tools"]
    rows = []
    for c, s in info["tests"]:
        values = [med[c, s, t] for t in tools]
        for t, x in zip(tools, values):
            v = samples[c, s, t]
            rows.append(
                (
                    c,
                    s,
                    t,
                    x,
                    min(v),
                    max(v),
                    1 + sum(y < x for y in values),
                    x / min(values),
                )
            )
    scores = {}
    for t in tools:
        group = [r for r in rows if r[2] == t]
        scores[t] = (
            geometric_mean(r[-1] for r in group),
            sum(r[-2] == 1 for r in group),
            sum(r[-1] > 1.2 for r in group),
        )
    return med, rows, scores


def write_csv(out, rows, scores):
    with (out / "summary.csv").open("w", encoding="utf-8", newline="") as f:
        w = csv.writer(f, lineterminator="\n")
        w.writerow(
            [
                "case",
                "step",
                "tool",
                "median_ms",
                "min_ms",
                "max_ms",
                "rank",
                "ratio_to_best",
            ]
        )
        for *row, ratio in rows:
            w.writerow([*row, round(ratio, 6)])
    with (out / "ranking.csv").open("w", encoding="utf-8", newline="") as f:
        w = csv.writer(f, lineterminator="\n")
        w.writerow(["tool", "geomean_relative_time", "wins", "over_20_percent"])
        for t, (score, wins, gaps) in sorted(scores.items(), key=lambda x: x[1][0]):
            w.writerow([t, round(score, 6), wins, gaps])


def write_artifacts_csv(out, cases, tools, bin_sizes, run_times):
    if not bin_sizes and not run_times:
        return
    with (out / "artifacts.csv").open("w", encoding="utf-8", newline="") as f:
        w = csv.writer(f, lineterminator="\n")
        w.writerow(
            [
                "case",
                "tool",
                "binary_bytes",
                "binary_kib",
                "run_median_ms",
                "run_min_ms",
                "run_max_ms",
            ]
        )
        for c in cases:
            for t in tools:
                szs = bin_sizes.get((c, t), [])
                rts = run_times.get((c, t), [])
                if not szs and not rts:
                    continue
                b = int(round(median(szs))) if szs else ""
                kib = round(b / 1024.0, 2) if isinstance(b, int) else ""
                rmed = round(median(rts), 4) if rts else ""
                rmin = round(min(rts), 4) if rts else ""
                rmax = round(max(rts), 4) if rts else ""
                w.writerow([c, t, b, kib, rmed, rmin, rmax])


def pdf(text, path, width):
    try:
        from weasyprint import CSS, HTML
    except ImportError as e:
        raise RuntimeError(
            "PDF needs WeasyPrint. Install requirements.txt, then use --report to retry."
        ) from e

    def layout(height):
        rule = CSS(string=f"@page {{size: {width}px {height}px; margin:0}}")
        return HTML(string=text).render(stylesheets=[rule])

    probe = layout(60000)
    if len(probe.pages) != 1:
        raise ValueError("Report too long. Select fewer cases.")
    height = math.ceil(probe.pages[0].anchors["end"][1]) + 32
    document = layout(height)
    if len(document.pages) != 1:
        raise ValueError("Unexpected page break in PDF")
    document.write_pdf(path)


def _wrap_html(title, tag, body_html):
    css = Path(__file__).with_name("report.css").read_text(encoding="utf-8")
    return (
        f'<!doctype html><html lang="ru"><meta charset="utf-8">'
        f'<meta name="viewport" content="width=device-width, initial-scale=1">'
        f"<title>{escape(title)} · {escape(tag)}</title>"
        f"<style>{css}</style><body>{body_html}</body></html>"
    )


def _hero_html(tag, title, subtitle, config_line):
    return (
        '<header class="hero">'
        '<div class="hero-top">'
        f'<span class="hero-badge">{escape(tag)}</span>'
        '<span class="dots"><i class="dot red"></i><i class="dot yellow"></i><i class="dot green"></i></span>'
        "</div>"
        f"<h1>{escape(title)}</h1>"
        f'<p class="hero-sub">{escape(subtitle)}</p>'
        f'<p class="hero-env">{escape(config_line)}</p>'
        "</header>"
    )


def _kpi_strip(items):
    cards = []
    for label, value, sub, cls in items:
        cards.append(
            '<div class="kpi">'
            f'<div class="kpi-label">{escape(label)}</div>'
            f'<div class="kpi-value {cls}">{escape(value)}</div>'
            f'<div class="kpi-sub">{escape(sub)}</div>'
            "</div>"
        )
    return '<div class="kpi-grid">' + "".join(cards) + "</div>"


def render(out, formats):
    info, v, bin_sizes, run_times = read_run_with_artifacts(out)
    med, rows, scores = aggregate(info, v)
    write_csv(out, rows, scores)
    tools = info["tools"]
    builds = info["builds"]
    variants = info["mode"] == "builds"
    compiler_name = info.get("compiler", "gcc").upper()
    artifact_cases = list(dict.fromkeys(c for c, _ in info["tests"]))
    if "csv" in formats:
        write_artifacts_csv(out, artifact_cases, tools, bin_sizes, run_times)

    def label(t):
        if t in builds:
            return t if variants else f"DCR · {t}"
        return NAMES.get(t, t)

    n = len(info["tests"])
    title = "Сравнение сборок DCR" if variants else "Сколько времени занимает сборка"
    version = " / ".join(
        dict.fromkeys(x["version"].split()[1] for x in builds.values())
    )
    tag = (
        f"DCR {version or 'bench'}  /  {compiler_name}  /  {info['platform']}  /  {info['date'][:10]}"
    )
    subtitle = (
        f"Вариантов: {len(tools)}   ·   Сценариев: {n}   ·   "
        f"Повторов: {info['rounds']}   ·   Замеров: {len(v) * info['rounds']}"
    )
    config = (
        f"{info['cpu']}  ·  CPU {', '.join(map(str, info['cpus']))}  ·  "
        f"{info.get('cc', 'gcc')} {info['flags']}"
    )
    md = [f"# {title}", "", tag, "", subtitle, "", config, ""]
    body = [_hero_html(tag, title, subtitle, config)]

    ranked = sorted(tools, key=lambda t: scores[t][0])
    leader = ranked[0]
    first_dcr = next((t for t in tools if t in builds), None)
    kpis = [
        (
            "Лидер рейтинга",
            label(leader),
            f"Индекс {scores[leader][0]:.3f}× · {scores[leader][1]}/{n} побед",
            "good",
        ),
    ]
    if first_dcr:
        dcr_rank = ranked.index(first_dcr) + 1
        kpis.append(
            (
                label(first_dcr),
                f"{scores[first_dcr][0]:.3f}×",
                f"#{dcr_rank} место · {scores[first_dcr][1]}/{n} первых мест",
                "accent" if dcr_rank == 1 else "brand",
            )
        )
        kpis.append(
            (
                "Отставания >20%",
                f"{scores[first_dcr][2]} / {n}",
                "сценариев у " + label(first_dcr),
                "good" if scores[first_dcr][2] == 0 else "",
            )
        )
    else:
        kpis.append(("Сценариев", str(n), f"Повторов: {info['rounds']}", "brand"))
        kpis.append(("Замеров", str(len(v) * info["rounds"]), info["flags"], ""))
    kpis.append(
        (
            "Компилятор",
            compiler_name,
            f"{info.get('cc', 'gcc')} · {info['flags']}",
            "",
        )
    )
    body.append(_kpi_strip(kpis))

    def section(heading, note, columns, lines, highlight=()):
        md.extend(
            [
                f"## {heading}",
                "",
                note,
                "",
                "| " + " | ".join(columns) + " |",
                "|---|" + "---:|" * (len(columns) - 1),
            ]
        )
        body.append(
            "<section>"
            '<div class="sec-bar">'
            f'<div class="sec-title-wrap"><h2>{escape(heading)}</h2></div>'
            '<span class="dots"><i class="dot red"></i><i class="dot yellow"></i><i class="dot green"></i></span>'
            "</div>"
            f'<p class="sec-note">{escape(note)}</p>'
            '<div class="sec-body"><div class="scroll"><table><thead><tr>'
        )
        for name in columns:
            body.append(f"<th>{escape(name)}</th>")
        body.append("</tr></thead><tbody>")
        for name, cells in lines:
            body.append(f"<tr><th>{escape(name)}</th>")
            parts = [name]
            for i, cell in enumerate(cells):
                if isinstance(cell, tuple):
                    val, vs, is_best, scale = cell
                    text = f"{val:.2f}"
                    parts.append(f"**{text}**" if is_best else text)
                    cls = "best" if is_best else ("focus" if i in highlight else "")
                    spread = f"{min(vs):.2f} – {max(vs):.2f}"
                    tip = " · ".join(f"{x:.3f}" for x in vs)
                    body.append(
                        f'<td class="{cls}" title="{tip}"><b>{text}</b><small>{spread}</small><i style="width:{scale:.2f}%"></i></td>'
                    )
                else:
                    parts.append(cell)
                    body.append(f"<td>{escape(cell)}</td>")
            body.append("</tr>")
            md.append("| " + " | ".join(parts) + " |")
        md.append("")
        body.append("</tbody></table></div></div></section>")

    ranknote = "Индекс — среднее геометрическое отношения времени к лучшему в каждом тесте. Меньше — лучше. Вес сценариев одинаковый."
    if variants:
        ranknote += (
            " Размер относится к самому DCR. Время сборки Cargo не входит в замеры."
        )
    section(
        "Итоги",
        ranknote,
        [
            "Сборка" if variants else "Система",
            "Индекс",
            "Первых мест",
            "Отставание >20%",
        ]
        + (["Размер, МиБ"] if variants else []),
        [
            (
                label(t),
                [
                    f"{scores[t][0]:.3f}×",
                    f"{scores[t][1]} / {n}",
                    f"{scores[t][2]} / {n}",
                ]
                + ([f"{builds[t]['bytes'] / 2**20:.2f}"] if variants else []),
            )
            for t in ranked
        ],
    )
    if builds and len(tools) > 1:
        comparison = []
        for t in builds:
            for ref in tools:
                if ref == t or (ref in builds and ref != tools[0]):
                    continue
                ratios = [med[c, s, t] / med[c, s, ref] for c, s in info["tests"]]
                comparison.append(
                    (
                        label(t) + " / " + label(ref),
                        [
                            str(sum(x < 0.95 for x in ratios)),
                            str(sum(0.95 <= x <= 1.05 for x in ratios)),
                            str(sum(x > 1.05 for x in ratios)),
                        ],
                    )
                )
        if comparison:
            section(
                "Сравнение по сценариям",
                "Для каждой пары считаем, где первая сборка быстрее второй, сопоставима с ней или медленнее. Порог — 5%.",
                ["Пара", "Быстрее", "В пределах ±5%", "Медленнее"],
                comparison,
            )
    intro = "Медианы в миллисекундах. Под каждым значением — минимум и максимум. Зелёным выделен лучший результат в строке."
    body.append(
        f'<div class="legend"><span>{intro}</span>'
        '<div class="legend-actions">'
        '<button onclick="document.body.classList.toggle(\'compact\')">Разброс</button>'
        '<button onclick="document.body.classList.toggle(\'light\')">Тема</button>'
        "</div></div>"
    )
    md += ["Медиана в миллисекундах. Минимум в строке выделен жирным.", ""]

    def cells(keys):
        values = [med[key] for key in keys]
        return [
            (x, v[k], x == min(values), 100 * x / max(values))
            for k, x in zip(keys, values)
        ]

    number = 0
    for step, (heading, note) in STEPS.items():
        cases = [c for c, s in info["tests"] if s == step]
        if not cases:
            continue
        number += 1
        section(
            f"{number:02} · {heading}",
            note,
            ["Проект"] + [label(t) for t in tools],
            [(CASES.get(c, c), cells([(c, step, t) for t in tools])) for c in cases],
            [i for i, t in enumerate(tools) if t in builds and not variants],
        )
    extras = [
        (c, t)
        for c, s in info["tests"]
        if s == "noop"
        for t in builds
        if (c, "noop2", t) in v
    ]
    if extras:
        number += 1
        section(
            f"{number:02} · DCR без изменений",
            "Три последовательных запуска после первой сборки. В рейтинг входит только первый.",
            ["Проект", "Первый", "Второй", "Третий"],
            [
                (
                    CASES.get(c, c) + (f" · {t}" if len(builds) > 1 else ""),
                    cells([(c, s, t) for s in ("noop", "noop2", "noop3")]),
                )
                for c, t in extras
            ],
        )
    size_cases = [
        c
        for c in artifact_cases
        if all((c, t) in bin_sizes and bin_sizes[(c, t)] for t in tools)
    ]
    if size_cases:
        number += 1

        def size_cells(case):
            vals = [median(bin_sizes[(case, t)]) / 1024.0 for t in tools]
            best = min(vals)
            hi = max(vals) or 1.0
            return [
                (
                    val,
                    [x / 1024.0 for x in bin_sizes[(case, t)]],
                    val == best,
                    100 * val / hi,
                )
                for t, val in zip(tools, vals)
            ]

        section(
            f"{number:02} · Размер итогового бинарника (КиБ)",
            "Размер исполняемого файла после первой сборки (clean). Подтверждает, что DCR собирает бинарники того же размера и с теми же флагами -O2 -DNDEBUG.",
            ["Проект"] + [label(t) for t in tools],
            [(CASES.get(c, c), size_cells(c)) for c in size_cases],
            [i for i, t in enumerate(tools) if t in builds and not variants],
        )
    run_cases = [
        c
        for c in artifact_cases
        if all((c, t) in run_times and run_times[(c, t)] for t in tools)
    ]
    if run_cases:
        number += 1

        def run_cells(case):
            vals = [median(run_times[(case, t)]) for t in tools]
            best = min(vals)
            hi = max(vals) or 1.0
            return [
                (
                    val,
                    run_times[(case, t)],
                    val == best,
                    100 * val / hi,
                )
                for t, val in zip(tools, vals)
            ]

        section(
            f"{number:02} · Скорость работы собранного бинарника (мс)",
            "Медианное время выполнения итогового бинарника (замеряется вне таймера сборки). Для Lua, SQLite и Zstandard выполняется CPU-нагрузка (200k итераций / CTE 50k строк / сжатие+распаковка 512 КиБ), подтверждающая идентичный уровень оптимизаций -O2.",
            ["Проект"] + [label(t) for t in tools],
            [(CASES.get(c, c), run_cells(c)) for c in run_cases],
            [i for i, t in enumerate(tools) if t in builds and not variants],
        )
    notes = [
        "Каждая пара проекта и системы собирается в новом каталоге. Очерёдность пар перемешивается в каждом раунде. Системный кеш не сбрасывается.",
        "Проверка результата программы, подготовка исходников и готовых .a и .so не входят во время. Каждый показанный запуск проверен. Небольшие различия могут быть шумом.",
    ]
    if {"cmake", "meson"}.intersection(tools):
        notes.append(
            "CMake и Meson включают настройку в первую сборку. Затем запускается Ninja. Входные правила Make и Ninja подготовлены заранее."
        )
    if any(c == "cmake" for c, _ in info["tests"]):
        notes.append(
            "Библиотека CMake подключается в DCR через provider, в CMake через add_subdirectory. Остальные системы собирают её отдельным вызовом Ninja перед приложением."
        )
    if variants:
        notes.append(
            "Сравниваются исполняемые файлы DCR. Флаги и исходники приложений одинаковы. Настройки Cargo приведены в описании профилей."
        )
    details = [
        f"{label(t)} · {d['path']} · {d['version']} · {d['bytes']} B"
        for t, d in builds.items()
    ]
    for name, options in info.get("cargo_overrides", {}).items():
        details.append(
            name + " · " + ", ".join(f"{key}={value}" for key, value in options.items())
        )
    versions = "   /   ".join(
        f"{k} {x}" if not x.lower().startswith(k.lower()) else x
        for k, x in info["versions"].items()
    )
    md += [
        "## Условия",
        "",
        *["- " + note for note in notes],
        "",
        *["- " + line for line in details],
        "",
        versions,
    ]
    body.append(
        "<section>"
        '<div class="sec-bar"><h2>Как читать результаты</h2>'
        '<span class="dots"><i class="dot red"></i><i class="dot yellow"></i><i class="dot green"></i></span></div>'
        '<div class="sec-body"><ul>'
        + "".join(f"<li>{escape(note)}</li>" for note in notes)
        + "</ul>"
        + "".join(f'<p class="meta">{escape(line)}</p>' for line in details)
        + f'<p class="meta">{escape(versions)}</p></div></section><div id="end"></div>'
    )
    text = _wrap_html(title, tag, "".join(body))
    if "md" in formats:
        (out / "results.md").write_text("\n".join(md) + "\n", encoding="utf-8")
    if "html" in formats:
        (out / "index.html").write_text(text, encoding="utf-8")
    if "pdf" in formats:
        pdf(text, out / "benchmark.pdf", max(1240, 360 + len(tools) * 170))
    write_badge(out, info, scores, ranked, label)
    _safe_print(
        "Ranking: " + ", ".join(f"{label(t)} {scores[t][0]:.3f}x" for t in ranked)
    )


def write_badge(out, info, scores, ranked, label):
    """Write a Shields.io endpoint JSON summary for README badges."""
    builds = info["builds"]
    n = len(info["tests"])
    first_dcr = next((t for t in ranked if t in builds), None)
    if not first_dcr:
        return
    dcr_score, dcr_wins, _ = scores[first_dcr]
    dcr_rank = ranked.index(first_dcr) + 1
    comp = info.get("compiler", "clang")
    ref = next((t for t in ranked if t == "ninja"), None) or next(
        (t for t in ranked if t != first_dcr), None
    )
    if ref:
        msg = (
            f"DCR {dcr_score:.3f}x vs {label(ref)} {scores[ref][0]:.3f}x "
            f"({dcr_wins}/{n} wins · {comp})"
        )
    else:
        msg = f"DCR {dcr_score:.3f}x ({n} scenarios · {comp})"
    color = "22c55e" if dcr_rank == 1 else ("4a5fd9" if dcr_score <= 1.05 else "eab308")
    payload = {
        "schemaVersion": 1,
        "label": "benchmarks",
        "message": msg,
        "color": color,
    }
    (out / "badge.json").write_text(json.dumps(payload, indent=2) + "\n", encoding="utf-8")


def render_compare(baseline_dir, candidate_dir, out, formats, tool=None):
    """Compare two completed benchmark runs and render delta CSV/MD/HTML/PDF."""
    base_info, base_v = read_run(baseline_dir)
    cand_info, cand_v = read_run(candidate_dir)
    base_med = {k: median(v) for k, v in base_v.items()}
    cand_med = {k: median(v) for k, v in cand_v.items()}

    def pick_tool(info):
        if tool:
            if tool not in info["tools"]:
                raise ValueError(f"Tool {tool!r} not in {info['tools']}")
            return tool
        for t in info["tools"]:
            if t in info["builds"]:
                return t
        return info["tools"][0]

    base_tool = pick_tool(base_info)
    cand_tool = pick_tool(cand_info)
    cand_set = {tuple(x) for x in cand_info["tests"]}
    shared = [tuple(x) for x in base_info["tests"] if tuple(x) in cand_set]
    if not shared:
        raise ValueError("No overlapping (case, step) tests between runs")

    rows = []
    for c, s in shared:
        old = base_med[c, s, base_tool]
        new = cand_med[c, s, cand_tool]
        delta_ms = new - old
        delta_pct = (new - old) / old * 100.0
        speedup = old / new
        rows.append((c, s, old, new, delta_ms, delta_pct, speedup))

    geo_speedup = geometric_mean(r[6] for r in rows)
    faster = sum(r[5] < -5.0 for r in rows)
    same = sum(-5.0 <= r[5] <= 5.0 for r in rows)
    slower = sum(r[5] > 5.0 for r in rows)
    best_gain = min(rows, key=lambda r: r[5])

    with (out / "compare.csv").open("w", encoding="utf-8", newline="") as f:
        w = csv.writer(f, lineterminator="\n")
        w.writerow(
            [
                "case",
                "step",
                "baseline_ms",
                "candidate_ms",
                "delta_ms",
                "delta_pct",
                "speedup",
            ]
        )
        for c, s, old, new, dms, dpct, spd in rows:
            w.writerow(
                [c, s, round(old, 4), round(new, 4), round(dms, 4), round(dpct, 2), round(spd, 4)]
            )

    title = "Сравнение прогонов (Baseline vs Candidate)"
    base_tag = f"{baseline_dir.name} ({base_tool})"
    cand_tag = f"{candidate_dir.name} ({cand_tool})"
    tag = f"{base_tag}  →  {cand_tag}"
    subtitle = (
        f"Общих сценариев: {len(rows)}   ·   Ускорение (geomean): {geo_speedup:.3f}×   ·   "
        f"Быстрее (>5%): {faster}   ·   В пределах ±5%: {same}   ·   Медленнее (>5%): {slower}"
    )
    config = (
        f"Baseline: {base_info.get('compiler', 'gcc')} / {base_info['date'][:10]}   ·   "
        f"Candidate: {cand_info.get('compiler', 'gcc')} / {cand_info['date'][:10]}"
    )

    md = [
        f"# {title}",
        "",
        tag,
        "",
        subtitle,
        "",
        config,
        "",
        "| Проект | Сценарий | Было, мс | Стало, мс | Δ мс | Δ % | Ускорение |",
        "|---|---|---:|---:|---:|---:|---:|",
    ]
    for c, s, old, new, dms, dpct, spd in rows:
        sign = "+" if dms > 0 else ""
        md.append(
            f"| {CASES.get(c, c)} | {STEPS.get(s, (s, ''))[0]} | {old:.2f} | {new:.2f} | "
            f"{sign}{dms:.2f} | {sign}{dpct:.1f}% | {spd:.2f}× |"
        )

    body = [
        _hero_html(tag, title, subtitle, config),
        _kpi_strip(
            [
                (
                    "Общее ускорение",
                    f"{geo_speedup:.3f}×",
                    "среднее геометрическое",
                    "good" if geo_speedup >= 1.0 else "bad",
                ),
                ("Быстрее (>5%)", f"{faster} / {len(rows)}", "улучшений", "good"),
                (
                    "Медленнее (>5%)",
                    f"{slower} / {len(rows)}",
                    "регрессий",
                    "good" if slower == 0 else "bad",
                ),
                (
                    "Лучший выигрыш",
                    f"{best_gain[5]:+.1f}%",
                    f"{CASES.get(best_gain[0], best_gain[0])} · {STEPS.get(best_gain[1], (best_gain[1], ''))[0]}",
                    "accent",
                ),
            ]
        ),
        '<div class="legend"><span>Зелёным отмечены ускорения больше 5%, красным — замедления больше 5%.</span>'
        '<div class="legend-actions">'
        '<button onclick="document.body.classList.toggle(\'light\')">Тема</button>'
        "</div></div>",
        "<section>"
        '<div class="sec-bar"><h2>Детальная дельта по сценариям</h2>'
        '<span class="dots"><i class="dot red"></i><i class="dot yellow"></i><i class="dot green"></i></span></div>'
        '<div class="sec-body"><div class="scroll"><table><thead><tr>'
        "<th>Сценарий</th><th>Было, мс</th><th>Стало, мс</th><th>Δ мс</th><th>Δ %</th><th>Ускорение</th>"
        "</tr></thead><tbody>",
    ]
    max_abs = max((abs(r[5]) for r in rows), default=1.0) or 1.0
    for c, s, old, new, dms, dpct, spd in rows:
        cls = "best" if dpct < -5.0 else ("worse" if dpct > 5.0 else "")
        width = min(100.0, abs(dpct) / max_abs * 100.0)
        row_name = f"{CASES.get(c, c)} · {STEPS.get(s, (s, ''))[0]}"
        body.append(
            f"<tr><th>{escape(row_name)}</th>"
            f"<td>{old:.2f}</td>"
            f"<td><b>{new:.2f}</b></td>"
            f'<td class="{cls}">{dms:+.2f}</td>'
            f'<td class="{cls}"><b>{dpct:+.1f}%</b><i style="width:{width:.1f}%"></i></td>'
            f'<td class="{cls}">{spd:.2f}×</td></tr>'
        )
    body.append("</tbody></table></div></div></section><div id=\"end\"></div>")

    text = _wrap_html(title, tag, "".join(body))
    if "md" in formats:
        (out / "compare.md").write_text("\n".join(md) + "\n", encoding="utf-8")
    if "html" in formats:
        (out / "compare.html").write_text(text, encoding="utf-8")
    if "pdf" in formats:
        pdf(text, out / "compare.pdf", 1240)
    _safe_print(
        f"Compare: geomean speedup {geo_speedup:.3f}x "
        f"(faster={faster}, same={same}, slower={slower})"
    )
