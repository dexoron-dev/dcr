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


REAL_CASES = {"lua", "sqlite", "zstd", "fmt"}


def _hero_html(pills, title, subtitle, config_line):
    pill_html = []
    for text, live in pills:
        if live:
            pill_html.append(
                f'<span class="bench-pill bench-pill--live">'
                f'<span class="bench-pill__dot"></span>{escape(text)}</span>'
            )
        else:
            pill_html.append(f'<span class="bench-pill">{escape(text)}</span>')
    return (
        '<header class="bench-hero">'
        f'<div class="bench-hero__meta">{"".join(pill_html)}</div>'
        f'<h1 class="bench-hero__title">{escape(title)}</h1>'
        f'<p class="bench-hero__lead">{escape(subtitle)}</p>'
        f'<p class="bench-hero__env">{escape(config_line)}</p>'
        "</header>"
    )


def _kpi_strip(items):
    cards = []
    for label, value, sub, variant in items:
        cls = f"overall-kpi overall-kpi--{variant}" if variant else "overall-kpi"
        cards.append(
            f'<div class="{cls}">'
            f'<div class="overall-kpi__label">{escape(label)}</div>'
            f'<div class="overall-kpi__value">{escape(value)}</div>'
            f'<div class="overall-kpi__sub">{escape(sub)}</div>'
            "</div>"
        )
    return '<div class="bench-overall__kpis">' + "".join(cards) + "</div>"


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
    title = "Сравнение сборок DCR" if variants else "Бенчмарки DCR"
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

    pills = [
        (f"DCR {version or 'bench'}", True),
        (compiler_name, False),
        (info["platform"], False),
        (info["date"][:10], False),
        (f"{n} сценариев · {info['rounds']} раундов", False),
    ]
    body = [_hero_html(pills, title, subtitle, config)]

    ranked = sorted(tools, key=lambda t: scores[t][0])
    leader = ranked[0]
    worst_ranked = ranked[-1] if len(ranked) >= 3 else None
    first_dcr = next((t for t in tools if t in builds), None)
    kpis = [
        (
            "Лидер рейтинга",
            label(leader),
            f"Индекс {scores[leader][0]:.3f}× · {scores[leader][1]}/{n} побед",
            "green",
        ),
    ]
    if first_dcr:
        dcr_rank = ranked.index(first_dcr) + 1
        kpis.append(
            (
                label(first_dcr),
                f"{scores[first_dcr][0]:.3f}×",
                f"#{dcr_rank} место · {scores[first_dcr][1]}/{n} первых мест",
                "dcr",
            )
        )
        kpis.append(
            (
                "Отставания >20%",
                f"{scores[first_dcr][2]} / {n}",
                "сценариев у " + label(first_dcr),
                "green" if scores[first_dcr][2] == 0 else "amber",
            )
        )
    else:
        kpis.append(("Сценариев", str(n), f"Повторов: {info['rounds']}", "dcr"))
        kpis.append(("Замеров", str(len(v) * info["rounds"]), info["flags"], ""))
    kpis.append(
        (
            "Компилятор",
            compiler_name,
            f"{info.get('cc', 'gcc')} · {info['flags']}",
            "amber",
        )
    )
    body.append(_kpi_strip(kpis))

    # ── Executive 2-column grid (Ranking bars + Pairwise / CMake spotlight) ──
    ranknote = "Индекс — среднее геометрическое отношения времени к лучшему в каждом тесте. Меньше — лучше. Вес сценариев одинаковый."
    if variants:
        ranknote += (
            " Размер относится к самому DCR. Время сборки Cargo не входит в замеры."
        )
    rank_cols = [
        "Сборка" if variants else "Система",
        "Индекс",
        "Первых мест",
        "Отставание >20%",
    ] + (["Размер, МиБ"] if variants else [])
    md.extend(
        [
            "## Итоги",
            "",
            ranknote,
            "",
            "| " + " | ".join(rank_cols) + " |",
            "|---|" + "---:|" * (len(rank_cols) - 1),
        ]
    )
    max_score = max(scores[t][0] for t in ranked) or 1.0
    ranking_items_html = []
    for pos, t in enumerate(ranked, start=1):
        sc, wins, lags = scores[t]
        md_cells = [label(t), f"{sc:.3f}×", f"{wins} / {n}", f"{lags} / {n}"]
        if variants:
            md_cells.append(f"{builds[t]['bytes'] / 2**20:.2f}")
        md.append("| " + " | ".join(md_cells) + " |")
        rcls = ["ranking-row"]
        if t in builds and not variants:
            rcls.append("ranking-row--dcr")
        if pos == 1:
            rcls.append("ranking-row--top")
        elif worst_ranked and t == worst_ranked:
            rcls.append("ranking-row--worst")
        bar_w = min(100.0, max(12.0, (1.0 / sc) * 100.0))
        extra_metric = (
            f'<span class="ranking-row__lag">{builds[t]["bytes"] / 2**20:.2f} МиБ</span>'
            if variants
            else f'<span class="ranking-row__lag">&gt;20%: {lags}</span>'
        )
        ranking_items_html.append(
            f'<div class="{" ".join(rcls)}">'
            f'<span class="ranking-row__pos">{pos}</span>'
            f'<span class="ranking-row__name">{escape(label(t))}</span>'
            f'<div class="ranking-bar-track"><div class="ranking-bar-fill" style="width:{bar_w:.1f}%"></div></div>'
            f'<div class="ranking-row__metrics">'
            f'<span class="ranking-row__index">{sc:.3f}×</span>'
            f'<span class="ranking-row__wins">{wins}/{n}</span>'
            f"{extra_metric}"
            "</div></div>"
        )
    md.append("")
    _ = max_score

    ranking_card_html = (
        '<div class="bench-card">'
        '<div class="bench-card__head">'
        '<div><h2 class="bench-card__title bench-card__title--amber">Общий рейтинг</h2>'
        f'<p class="bench-card__subtitle">{escape(ranknote)}</p></div>'
        "</div>"
        f'<div class="ranking-list">{"".join(ranking_items_html)}</div>'
        "</div>"
    )

    pairwise_rows_html = []
    cmake_spotlight_html = ""
    if builds and len(tools) > 1:
        comparison_md = []
        for t in builds:
            for ref in tools:
                if ref == t or (ref in builds and ref != tools[0]):
                    continue
                ratios = [med[c, s, t] / med[c, s, ref] for c, s in info["tests"]]
                faster = sum(x < 0.95 for x in ratios)
                similar = sum(0.95 <= x <= 1.05 for x in ratios)
                slower = sum(x > 1.05 for x in ratios)
                total = len(ratios) or 1
                gm_speedup = geometric_mean(1.0 / x for x in ratios)
                comparison_md.append(
                    (
                        label(t) + " / " + label(ref),
                        [str(faster), str(similar), str(slower)],
                    )
                )
                pairwise_rows_html.append(
                    '<div class="pairwise-row">'
                    '<div class="pairwise-row__top">'
                    f'<span class="pairwise-row__name">{escape(label(t))} vs {escape(label(ref))}</span>'
                    '<div class="pairwise-row__counts">'
                    f'<span class="count--faster">+{faster}</span>'
                    f'<span class="count--similar">={similar}</span>'
                    f'<span class="count--slower">−{slower}</span>'
                    f'<span class="count--similar">{gm_speedup:.2f}×</span>'
                    "</div></div>"
                    '<div class="pairwise-bar">'
                    f'<div class="pairwise-bar__faster" style="width:{100*faster/total:.1f}%"></div>'
                    f'<div class="pairwise-bar__similar" style="width:{100*similar/total:.1f}%"></div>'
                    f'<div class="pairwise-bar__slower" style="width:{100*slower/total:.1f}%"></div>'
                    "</div></div>"
                )
        if comparison_md:
            md.extend(
                [
                    "## Сравнение по сценариям",
                    "",
                    "Для каждой пары считаем, где первая сборка быстрее второй, сопоставима с ней или медленнее. Порог — 5%.",
                    "",
                    "| Пара | Быстрее | В пределах ±5% | Медленнее |",
                    "|---|---:|---:|---:|",
                    *[
                        "| " + " | ".join([name, *vals]) + " |"
                        for name, vals in comparison_md
                    ],
                    "",
                ]
            )
        if not variants and first_dcr and "cmake" in tools:
            cm_ratios = [med[c, s, "cmake"] / med[c, s, first_dcr] for c, s in info["tests"]]
            cm_gm = geometric_mean(cm_ratios)
            cm_faster = sum(med[c, s, first_dcr] / med[c, s, "cmake"] < 0.95 for c, s in info["tests"])
            noop_pairs = [med[c, s, "cmake"] / med[c, s, first_dcr] for c, s in info["tests"] if s == "noop"]
            cm_noop = geometric_mean(noop_pairs) if noop_pairs else None
            cmake_spotlight_html = (
                '<div class="cmake-kpis">'
                f'<div class="cmake-kpi"><div class="cmake-kpi__value">{cm_gm:.2f}×</div>'
                '<div class="cmake-kpi__label">быстрее CMake (geomean)</div></div>'
                f'<div class="cmake-kpi"><div class="cmake-kpi__value cmake-kpi__value--neutral">{cm_faster}/{n}</div>'
                '<div class="cmake-kpi__label">сценариев быстрее CMake</div></div>'
                f'<div class="cmake-kpi"><div class="cmake-kpi__value">{f"{cm_noop:.2f}×" if cm_noop else "—"}</div>'
                '<div class="cmake-kpi__label">ускорение на noop</div></div>'
                "</div>"
            )

    if pairwise_rows_html:
        card_cls = "bench-card bench-card--cmake" if cmake_spotlight_html else "bench-card"
        pairwise_card_html = (
            f'<div class="{card_cls}">'
            '<div class="bench-card__head">'
            '<div><h2 class="bench-card__title">Сравнение лицом к лицу</h2>'
            '<p class="bench-card__subtitle">Порог различия ±5%. Зелёный — быстрее, серый — паритет, красный — медленнее.</p></div>'
            "</div>"
            f"{cmake_spotlight_html}"
            f'<div class="pairwise-block">{"".join(pairwise_rows_html)}</div>'
            "</div>"
        )
        body.append(
            f'<div class="bench-exec-grid">{ranking_card_html}{pairwise_card_html}</div>'
        )
    else:
        body.append(f'<div style="margin-top:18px">{ranking_card_html}</div>')

    # ── Best & Worst Highlights for DCR (systems mode, >=2 tools, >=2 scenarios) ──
    if not variants and first_dcr and len(tools) >= 2 and n >= 2:
        others = [t for t in tools if t != first_dcr]
        wins_list = []
        gaps_list = []
        for c, s in info["tests"]:
            d_ms = med[c, s, first_dcr]
            best_other = min(others, key=lambda t: med[c, s, t])
            bo_ms = med[c, s, best_other]
            spd = bo_ms / d_ms
            if spd >= 1.0:
                wins_list.append((spd, c, s, d_ms, best_other, bo_ms))
            else:
                gaps_list.append((d_ms / bo_ms, c, s, d_ms, best_other, bo_ms))
        wins_list.sort(key=lambda x: x[0], reverse=True)
        gaps_list.sort(key=lambda x: x[0], reverse=True)
        if wins_list or gaps_list:
            def _hl_items(items, is_best):
                if not items:
                    msg = "Нет отставаний от конкурентов!" if not is_best else "—"
                    return f'<li class="highlight-item"><span class="highlight-item__step">{msg}</span></li>'
                out_li = []
                for factor, c, s, d_ms, ref_t, r_ms in items[:5]:
                    cname = CASES.get(c, c)
                    sname = STEPS.get(s, (s, ""))[0]
                    pill_cls = "highlight-badge__pill--best" if is_best else "highlight-badge__pill--worst"
                    pill_txt = f"{factor:.2f}× быстрее" if is_best else f"{factor:.2f}× медленнее"
                    out_li.append(
                        '<li class="highlight-item">'
                        '<div class="highlight-item__main">'
                        f'<span class="highlight-item__title">{escape(cname)} <span class="highlight-item__step">· {escape(sname)}</span></span>'
                        f'<span class="highlight-item__times"><strong>{d_ms:.2f} мс</strong> vs {escape(label(ref_t))} {r_ms:.2f} мс</span>'
                        "</div>"
                        '<div class="highlight-badge">'
                        f'<span class="highlight-badge__pill {pill_cls}">{pill_txt}</span>'
                        "</div></li>"
                    )
                return "".join(out_li)

            body.append(
                '<div class="bench-highlights-grid">'
                '<div class="bench-card bench-card--best">'
                '<div class="bench-card__head"><div>'
                '<h2 class="bench-card__title">Лучшие сценарии DCR</h2>'
                '<p class="bench-card__subtitle">Топ побед DCR против ближайшего конкурента</p>'
                f'</div></div><ul class="highlight-list">{_hl_items(wins_list, True)}</ul></div>'
                '<div class="bench-card bench-card--worst">'
                '<div class="bench-card__head"><div>'
                '<h2 class="bench-card__title">Где есть запас для роста</h2>'
                '<p class="bench-card__subtitle">Наибольшие отставания от лидера строки</p>'
                f'</div></div><ul class="highlight-list">{_hl_items(gaps_list, False)}</ul></div>'
                "</div>"
            )

    # ── Detailed tables toolbar, suite filter, legend & step jump chips ──
    has_real = any(c in REAL_CASES for c, _ in info["tests"])
    has_syn = any(c not in REAL_CASES for c, _ in info["tests"])
    step_anchors = []
    num_preview = 0
    for step, (heading, _) in STEPS.items():
        if any(s == step for _, s in info["tests"]):
            num_preview += 1
            step_anchors.append((f"step-{step}", f"{num_preview:02} · {heading}"))

    filter_html = ""
    if has_real and has_syn:
        filter_html = (
            '<div class="suite-filters" role="group" aria-label="Фильтр проектов">'
            '<button class="suite-filter" data-filter="all" aria-pressed="true" onclick="filterSuite(\'all\', this)">Все</button>'
            '<button class="suite-filter" data-filter="synthetic" aria-pressed="false" onclick="filterSuite(\'synthetic\', this)">Синтетика</button>'
            '<button class="suite-filter" data-filter="real" aria-pressed="false" onclick="filterSuite(\'real\', this)">Реальные</button>'
            "</div>"
        )
    jump_html = ""
    if step_anchors:
        chips = "".join(
            f'<a class="step-jump-chip" href="#{aid}">{escape(lbl)}</a>'
            for aid, lbl in step_anchors
        )
        jump_html = f'<div class="step-jump-nav"><span class="step-jump-label">Перейти:</span>{chips}</div>'

    body.append(
        '<div class="tables-toolbar">'
        '<div class="tables-header">'
        f"{filter_html or '<div><strong>Детальные таблицы по этапам</strong></div>'}"
        '<div class="legend-actions">'
        '<button class="tool-btn" onclick="document.body.classList.toggle(\'compact\')">Разброс min–max</button>'
        '<button class="tool-btn" onclick="document.body.classList.toggle(\'light\')">Светлая / тёмная</button>'
        "</div></div>"
        '<div class="table-legend">'
        '<span class="legend-item"><span class="legend-swatch legend-swatch--dcr"></span>Колонка DCR</span>'
        '<span class="legend-item"><span class="legend-swatch legend-swatch--top1"></span>Лучший результат (#1)</span>'
        '<span class="legend-item"><span class="legend-swatch legend-swatch--worst"></span>Медленнее всех в строке</span>'
        '<span class="legend-item"><span class="legend-rank-sample">1</span>Место в строке</span>'
        "</div>"
        f"{jump_html}"
        "</div>"
    )
    md += ["Медиана в миллисекундах. Минимум в строке выделен жирным.", ""]

    def render_metric_section(
        sec_id, heading, note, columns, row_entries, dcr_col_indices, unit="мс"
    ):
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
        th_cells = [f"<th>{escape(columns[0])}</th>"]
        for idx, col_name in enumerate(columns[1:]):
            th_cls = ' class="bench-th--dcr"' if idx in dcr_col_indices else ""
            th_cells.append(f"<th{th_cls}>{escape(col_name)}</th>")

        tr_html = []
        for case_id, row_label, cell_list in row_entries:
            is_real = case_id in REAL_CASES
            badge = '<span class="project-badge">REAL</span>' if is_real else ""
            md_parts = [row_label]
            tds = [
                f'<th class="bench-td--project"><div class="project-name">{escape(row_label)}{badge}</div></th>'
            ]
            # cell_list items: (val, samples, rank, ratio_to_best, is_best, is_worst)
            for idx, (val, vs, rk, ratio, is_best, is_worst) in enumerate(cell_list):
                text = f"{val:.2f}"
                md_parts.append(f"**{text}**" if is_best else text)
                is_dcr = idx in dcr_col_indices
                td_cls = "bench-td--metric bench-td--dcr" if is_dcr else "bench-td--metric"
                c_cls = ["bench-cell"]
                if is_dcr:
                    c_cls.append("bench-cell--dcr")
                if is_best:
                    c_cls.append("bench-cell--top1")
                elif is_worst:
                    c_cls.append("bench-cell--worst")
                spread = f"{min(vs):.2f}–{max(vs):.2f}"
                tip = " · ".join(f"{x:.3f}" for x in vs)
                ratio_str = "лучший" if is_best else f"{ratio:.2f}×"
                tds.append(
                    f'<td class="{td_cls}" title="{tip}">'
                    f'<div class="{" ".join(c_cls)}">'
                    f'<span class="bench-cell__rank">{rk}</span>'
                    f'<span class="bench-cell__ms">{text} {unit}</span>'
                    f'<span class="bench-cell__ratio">{ratio_str}</span>'
                    f'<span class="bench-cell__spread">{spread}</span>'
                    "</div></td>"
                )
            md.append("| " + " | ".join(md_parts) + " |")
            data_attr = f' data-real="{"true" if is_real else "false"}"' if case_id else ""
            tr_html.append(f"<tr{data_attr}>{''.join(tds)}</tr>")
        md.append("")
        body.append(
            f'<section class="bench-step-section" id="{escape(sec_id)}">'
            '<div class="bench-step-head">'
            f'<h2 class="bench-step-title">{escape(heading)}</h2>'
            f'<p class="bench-step-desc">{escape(note)}</p>'
            "</div>"
            '<div class="bench-table-scroll"><table class="bench-table">'
            f'<thead><tr>{"".join(th_cells)}</tr></thead>'
            f'<tbody>{"".join(tr_html)}</tbody>'
            "</table></div></section>"
        )

    def make_cells(keys):
        values = [med[k] for k in keys]
        lo = min(values)
        hi = max(values)
        mark_worst = len(values) >= 3 and hi > lo
        out_cells = []
        for k, x in zip(keys, values):
            rk = 1 + sum(y < x for y in values)
            out_cells.append((x, v[k], rk, x / lo if lo else 1.0, x == lo, mark_worst and x == hi))
        return out_cells

    dcr_indices = [i for i, t in enumerate(tools) if t in builds and not variants]
    number = 0
    for step, (heading, note) in STEPS.items():
        cases = [c for c, s in info["tests"] if s == step]
        if not cases:
            continue
        number += 1
        render_metric_section(
            f"step-{step}",
            f"{number:02} · {heading}",
            note,
            ["Проект"] + [label(t) for t in tools],
            [
                (c, CASES.get(c, c), make_cells([(c, step, t) for t in tools]))
                for c in cases
            ],
            dcr_indices,
            unit="мс",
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
        render_metric_section(
            "step-noop-steady",
            f"{number:02} · DCR без изменений",
            "Три последовательных запуска после первой сборки. В рейтинг входит только первый.",
            ["Проект", "Первый", "Второй", "Третий"],
            [
                (
                    c,
                    CASES.get(c, c) + (f" · {t}" if len(builds) > 1 else ""),
                    make_cells([(c, s, t) for s in ("noop", "noop2", "noop3")]),
                )
                for c, t in extras
            ],
            [],
            unit="мс",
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
            lo = min(vals)
            hi = max(vals)
            mark_worst = len(vals) >= 3 and hi > lo * 1.01
            return [
                (
                    val,
                    [x / 1024.0 for x in bin_sizes[(case, t)]],
                    1 + sum(y < val for y in vals),
                    val / lo if lo else 1.0,
                    val == lo,
                    mark_worst and val == hi,
                )
                for t, val in zip(tools, vals)
            ]

        render_metric_section(
            "step-binary-size",
            f"{number:02} · Размер итогового бинарника (КиБ)",
            "Размер исполняемого файла после первой сборки (clean). Подтверждает, что DCR собирает бинарники того же размера и с теми же флагами -O2 -DNDEBUG.",
            ["Проект"] + [label(t) for t in tools],
            [(c, CASES.get(c, c), size_cells(c)) for c in size_cases],
            dcr_indices,
            unit="КиБ",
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
            lo = min(vals)
            hi = max(vals)
            mark_worst = len(vals) >= 3 and hi > lo * 1.05
            return [
                (
                    val,
                    run_times[(case, t)],
                    1 + sum(y < val for y in vals),
                    val / lo if lo else 1.0,
                    val == lo,
                    mark_worst and val == hi,
                )
                for t, val in zip(tools, vals)
            ]

        render_metric_section(
            "step-binary-runtime",
            f"{number:02} · Скорость работы собранного бинарника (мс)",
            "Медианное время выполнения итогового бинарника (замеряется вне таймера сборки). Для Lua, SQLite и Zstandard выполняется CPU-нагрузка (200k итераций / CTE 50k строк / сжатие+распаковка 512 КиБ), подтверждающая идентичный уровень оптимизаций -O2.",
            ["Проект"] + [label(t) for t in tools],
            [(c, CASES.get(c, c), run_cells(c)) for c in run_cases],
            dcr_indices,
            unit="мс",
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

    env_items = [
        ("Процессор", info["cpu"]),
        ("Ядра / потоки", f"CPU {', '.join(map(str, info['cpus']))}"),
        ("Флаги сборки", f"{info.get('cc', 'gcc')} {info['flags']}"),
        ("Платформа", f"{info['platform']} · {info['date'][:10]}"),
    ]
    for line in details:
        env_items.append(("DCR сборка", line))
    env_grid_html = "".join(
        '<div class="env-item">'
        f'<div class="env-item__label">{escape(k)}</div>'
        f'<div class="env-item__value">{escape(val)}</div></div>'
        for k, val in env_items
    )
    tool_ver_html = "".join(
        '<div class="tool-ver">'
        f'<span class="tool-ver__name">{escape(k)}</span>'
        f'<span class="tool-ver__val">{escape(val)}</span></div>'
        for k, val in info["versions"].items()
    )
    filter_js = (
        "<script>"
        "function filterSuite(mode, btn){"
        "document.querySelectorAll('.suite-filter').forEach(b=>b.setAttribute('aria-pressed', String(b===btn)));"
        "document.querySelectorAll('tr[data-real]').forEach(tr=>{"
        "var r=tr.getAttribute('data-real')==='true';"
        "var show=mode==='all'||(mode==='real'&&r)||(mode==='synthetic'&&!r);"
        "tr.classList.toggle('tr-hidden', !show);"
        "});}"
        "</script>"
    )
    body.append(
        '<div class="bench-card env-card">'
        '<div class="bench-card__head"><h2 class="bench-card__title bench-card__title--amber">Окружение и методология</h2></div>'
        f'<div class="env-grid">{env_grid_html}</div>'
        '<p class="tools-versions__label">Версии инструментов</p>'
        f'<div class="tools-versions__grid">{tool_ver_html}</div>'
        '<ul class="methodology-list">'
        + "".join(f"<li>{escape(note)}</li>" for note in notes)
        + f'</ul></div><div id="end"></div>{filter_js}'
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

    cmp_pills = [
        (f"{base_tag} → {cand_tag}", True),
        (f"{len(rows)} сценариев", False),
        (f"geomean {geo_speedup:.3f}×", False),
    ]
    body = [
        _hero_html(cmp_pills, title, subtitle, config),
        _kpi_strip(
            [
                (
                    "Общее ускорение",
                    f"{geo_speedup:.3f}×",
                    "среднее геометрическое",
                    "green" if geo_speedup >= 1.0 else "bad",
                ),
                ("Быстрее (>5%)", f"{faster} / {len(rows)}", "улучшений", "green"),
                (
                    "Медленнее (>5%)",
                    f"{slower} / {len(rows)}",
                    "регрессий",
                    "green" if slower == 0 else "bad",
                ),
                (
                    "Лучший выигрыш",
                    f"{best_gain[5]:+.1f}%",
                    f"{CASES.get(best_gain[0], best_gain[0])} · {STEPS.get(best_gain[1], (best_gain[1], ''))[0]}",
                    "amber",
                ),
            ]
        ),
        '<div class="tables-toolbar"><div class="tables-header">'
        "<span>Зелёным отмечены ускорения больше 5%, красным — замедления больше 5%.</span>"
        '<div class="legend-actions">'
        '<button class="tool-btn" onclick="document.body.classList.toggle(\'light\')">Светлая / тёмная</button>'
        "</div></div></div>",
        '<section class="bench-step-section">'
        '<div class="bench-step-head"><h2 class="bench-step-title">Детальная дельта по сценариям</h2></div>'
        '<div class="bench-table-scroll"><table class="bench-table"><thead><tr>'
        "<th>Сценарий</th><th>Было, мс</th><th>Стало, мс</th><th>Δ мс</th><th>Δ %</th><th>Ускорение</th>"
        "</tr></thead><tbody>",
    ]
    max_abs = max((abs(r[5]) for r in rows), default=1.0) or 1.0
    for c, s, old, new, dms, dpct, spd in rows:
        cls = "best" if dpct < -5.0 else ("worse" if dpct > 5.0 else "")
        width = min(100.0, abs(dpct) / max_abs * 100.0)
        row_name = f"{CASES.get(c, c)} · {STEPS.get(s, (s, ''))[0]}"
        body.append(
            f'<tr><th class="bench-td--project"><div class="project-name">{escape(row_name)}</div></th>'
            f'<td class="plain-cell">{old:.2f}</td>'
            f'<td class="plain-cell"><b>{new:.2f}</b></td>'
            f'<td class="plain-cell {cls}">{dms:+.2f}</td>'
            f'<td class="plain-cell {cls}"><b>{dpct:+.1f}%</b><i style="width:{width:.1f}%"></i></td>'
            f'<td class="plain-cell {cls}">{spd:.2f}×</td></tr>'
        )
    body.append('</tbody></table></div></section><div id="end"></div>')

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
