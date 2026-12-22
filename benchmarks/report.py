"""One validated dataset feeds CSV, Markdown, HTML and a single-page PDF."""

import csv
import json
import math
from collections import defaultdict
from html import escape
from pathlib import Path
from statistics import geometric_mean, median

CASES = {
    "tiny": "C · 1 файл",
    "c": "C · 13 файлов",
    "cpp": "C++ · 7 файлов",
    "native": "Своя библиотека",
    "cmake": "Библиотека CMake",
    "pkg": "zlib · pkg-config",
    "static": "Локальная .a",
    "shared": "Локальная .so",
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
}
NAMES = {
    "make": "GNU Make",
    "ninja": "Ninja",
    "cmake": "CMake + Ninja",
    "meson": "Meson + Ninja",
}


def read_run(out):
    info = json.loads((out / "environment.json").read_text())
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
    with (out / "raw.csv").open() as f:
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
    if (
        set(samples) != expected
        or any(len(v) != info["rounds"] for v in samples.values())
        or any(len(v) != 1 for v in outputs.values())
    ):
        raise ValueError("Missing or inconsistent results")
    return info, {k: list(v.values()) for k, v in samples.items()}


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
    with (out / "summary.csv").open("w") as f:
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
    with (out / "ranking.csv").open("w") as f:
        w = csv.writer(f, lineterminator="\n")
        w.writerow(["tool", "geomean_relative_time", "wins", "over_20_percent"])
        for t, (score, wins, gaps) in sorted(scores.items(), key=lambda x: x[1][0]):
            w.writerow([t, round(score, 6), wins, gaps])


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


def render(out, formats):
    info, v = read_run(out)
    med, rows, scores = aggregate(info, v)
    write_csv(out, rows, scores)
    tools = info["tools"]
    builds = info["builds"]
    variants = info["mode"] == "builds"

    def label(t):
        if t in builds:
            return t if variants else f"DCR · {t}"
        return NAMES[t]

    n = len(info["tests"])
    title = "Сравнение сборок DCR" if variants else "Сколько времени занимает сборка"
    version = " / ".join(
        dict.fromkeys(x["version"].split()[1] for x in builds.values())
    )
    tag = f"DCR {version}  /  {info['platform']}  /  {info['date'][:10]}"
    subtitle = f"Вариантов: {len(tools)}   ·   Сценариев: {n}   ·   Повторов: {info['rounds']}   ·   Замеров: {len(v) * info['rounds']}"
    config = (
        f"{info['cpu']}  ·  CPU {', '.join(map(str, info['cpus']))}  ·  {info['flags']}"
    )
    md = [f"# {title}", "", tag, "", subtitle, "", config, ""]
    body = [
        f"<header><strong>{escape(tag)}</strong><h1>{title}</h1>{subtitle}<br>{escape(config)}</header>"
    ]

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
            f'<section><h2>{escape(heading)}</h2><p>{escape(note)}</p><div class="scroll"><table><thead><tr>'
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
        body.append("</tbody></table></div></section>")

    ranked = sorted(tools, key=lambda t: scores[t][0])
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
        f'<div class="legend">{intro} <button onclick="document.body.classList.toggle(\'compact\')">Разброс</button></div>'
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
            [(CASES[c], cells([(c, step, t) for t in tools])) for c in cases],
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
        section(
            f"{number + 1:02} · DCR без изменений",
            "Три последовательных запуска после первой сборки. В рейтинг входит только первый.",
            ["Проект", "Первый", "Второй", "Третий"],
            [
                (
                    CASES[c] + (f" · {t}" if len(builds) > 1 else ""),
                    cells([(c, s, t) for s in ("noop", "noop2", "noop3")]),
                )
                for c, t in extras
            ],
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
        "<section><h2>Как читать результаты</h2><ul>"
        + "".join(f"<li>{escape(note)}</li>" for note in notes)
        + "</ul>"
        + "".join(f'<p class="meta">{escape(line)}</p>' for line in details)
        + f'<p class="meta">{escape(versions)}</p></section><div id="end"></div>'
    )
    css = Path(__file__).with_name("report.css").read_text()
    text = (
        f'<!doctype html><html lang="ru"><meta charset="utf-8"><meta name="viewport" content="width=device-width, initial-scale=1"><title>{title} · {escape(tag)}</title><style>{css}</style><body>'
        + "".join(body)
        + "</body></html>"
    )
    if "md" in formats:
        (out / "results.md").write_text("\n".join(md) + "\n")
    if "html" in formats:
        (out / "index.html").write_text(text)
    if "pdf" in formats:
        pdf(text, out / "benchmark.pdf", max(1200, 350 + len(tools) * 165))
    print("Ranking:", ", ".join(f"{label(t)} {scores[t][0]:.3f}x" for t in ranked))
