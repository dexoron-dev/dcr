# Бенчмарки DCR

В наборе **10 синтетических проектов (56 сценариев)** и **4 реальных проекта (`--suite real`: полноценные CLI Lua 5.4.7, SQLite 3, Meta Zstandard 1.5.7 и C++ `fmt` 11.1.4 — ещё 20 сценариев)**. Базовый компилятор — **Clang** (`--compiler clang`), также поддерживается `--compiler gcc`. Работает на **Linux, macOS и Windows**. Можно сравнивать системы сборки, разные бинарники самого DCR или два сохранённых прогона (`--compare`).

Оформление HTML и PDF отчётов приведено к стилю сайта DCR (тёмная палитра с переключением темы в браузере, карточки KPI и таблицы с пропорциональными полосами). Каждый прогон также формирует `badge.json` (Shields.io endpoint) для бейджа в `README.md`.

### Реальные проекты в `examples/`

Эталонные конфиги `dcr.toml` для сборки настоящих upstream-проектов лежат прямо в репозитории (исходники не дублируются в git-историю DCR, а загружаются по зафиксированным тегам):
- [`examples/lua/`](../examples/lua/README.md) — полноценный интерпретатор **Lua 5.4.7** (`lua`, ~34 файла C, ~30k LOC, без обёрток)
- [`examples/sqlite/`](../examples/sqlite/README.md) — полноценная утилита **`sqlite3`** (`sqlite3.c` + `shell.c`, ~280k LOC, без обёрток)
- [`examples/zstd/`](../examples/zstd/README.md) — полноценный **Meta `zstd` 1.5.7** (~40 production-файлов C в 5 подкаталогах, ~100k+ LOC, без обёрток)
- [`examples/fmt/`](../examples/fmt/README.md) — C++17 + **`fmt::fmt` 11.1.4** через Git CMake-провайдер DCR

```sh
# Запустить только реальные проекты (исходники скачиваются и кэшируются вне таймера):
python3 benchmarks/bench.py --suite real --systems dcr make ninja cmake --formats csv md html
# Запустить всё вместе (синтетика + реальные проекты):
python3 benchmarks/bench.py --suite all --systems dcr make ninja cmake --formats csv md html
```

| Результаты | HTML | PDF для Telegram | Markdown | Замеры |
|---|---|---|---|---|
| DCR, GNU Make, Ninja, CMake и Meson | [HTML](results/systems/index.html) | [PDF](results/systems/benchmark.pdf) | [Таблицы](results/systems/results.md) | [CSV](results/systems/raw.csv) |
| DCR release, fast и o3 | [HTML](results/builds/index.html) | [PDF](results/builds/benchmark.pdf) | [Таблицы](results/builds/results.md) | [CSV](results/builds/raw.csv) |

## Быстрый старт

Команды ниже выполняются из корня репозитория. Нужен Linux с Python 3.11+, GCC, G++, binutils и установленным Rust/Cargo для сборки DCR. Для полного набора нужны также GNU Make, Ninja, CMake, pkg-config, заголовки zlib, Meson и WeasyPrint с системными библиотеками Pango и шрифтом с кириллицей. Проверить работу на одном проекте можно без Meson и WeasyPrint.

```sh
python3 benchmarks/bench.py --build --systems dcr make ninja --cases c --steps clean noop --formats csv md html
# С GCC вместо базового Clang:
python3 benchmarks/bench.py --compiler gcc --systems dcr make ninja cmake --cases c cmake --formats csv md html
# Сравнение двух прогонов (было -> стало):
python3 benchmarks/bench.py --compare target/benchmarks/OLD target/benchmarks/NEW --formats csv md html
```

Полный запуск с PDF и тремя последовательными повторами без правок:

```sh
python3 -m venv benchmarks/.venv
. benchmarks/.venv/bin/activate
python -m pip install -r benchmarks/requirements.txt
python benchmarks/bench.py --build --steady
python benchmarks/bench.py --mode builds --build --steady
```

В начале запуска скрипт печатает каталог результатов. По умолчанию это новый `target/benchmarks/<дата-время>/`. Флаг `--out` принимает путь к ещё не существующему каталогу. Готовые отчёты в `benchmarks/results/` не перезаписываются обычным запуском.

## Выбор сценариев

```sh
python benchmarks/bench.py --list
python benchmarks/bench.py --systems dcr make ninja --cases c cpp --steps clean header
python benchmarks/bench.py --systems dcr --tests cmake:noop cmake:library native:noop pkg:noop --steady --rounds 9
python benchmarks/bench.py --mode builds --dcr release fast --tests tiny:clean cpp:source --jobs 2
```

| Проект | Что собирается |
|---|---|
| `tiny` | Один main.c |
| `c` | main.c и 12 файлов C |
| `cpp` | main.cpp и 6 файлов C++ с std::array и std::accumulate |
| `scale` | Крупный проект: main.c и 64 файла C |
| `native` | Приложение на C и статическая библиотека из четырёх исходников, описанная средствами каждой системы |
| `workspace` | Workspace из двух статических библиотек (`math` → `core`) и приложения (`bench`) |
| `cmake` | То же приложение с библиотекой CMake через именованную цель |
| `pkg` | Системная zlib через pkg-config, вызов compressBound |
| `static` | Локальный архив libcore.a |
| `shared` | Локальная библиотека libcore.so |

У всех проектов есть `clean` (первая сборка), `noop` (без изменений), `source` (правка main), `header` (правка общего заголовка), `rebuild` (полная пересборка с сохранённой конфигурацией). У `native`, `workspace` и `cmake` есть также `library` (правка функции библиотеки) и `dep_header` (правка публичного заголовка зависимости). Фильтры пересекаются. Скрипт всегда создаёт базовую сборку для инкрементальных тестов, но учитывает её время только при выборе `clean`. Не выбранные правки не применяются. В полной серии изменения накапливаются в указанном порядке, `rebuild` выполняется последним.

## Сравнение сборок DCR

`--build` собирает выбранные пресеты до начала замеров через Cargo с `--locked`. Без флага используются существующие бинарники. Для сравнения профилей приложения всегда собираются командой `dcr build --release` с одинаковыми флагами C и C++. Оценивается скорость работы самого DCR, а время компиляции Rust в результат не входит.

| Имя | Путь относительно корня | Параметры Cargo в этой ревизии |
|---|---|---|
| `release` | `target/release/dcr` | `opt-level=3`, `lto="thin"`, `codegen-units=4`, `panic="abort"`, `strip=true` |
| `release-max` | `target/release-max/dcr` | `opt-level=3`, `lto="fat"`, `codegen-units=1`, `panic="abort"`, `strip=true` (максимум для локальной сборки) |
| `release-small` | `target/release-small/dcr` | `opt-level="s"`, `lto="thin"`, `codegen-units=1` |
| `fast` | `target/fast/dcr` | `opt-level=1`, без LTO, `codegen-units=16` |
| `dev` | `target/debug/dcr` | Профиль dev, только при явном выборе |

Для максимальной нативной производительности на своей машине (fat LTO + `codegen-units=1` + инструкции текущего CPU, а на Linux ещё и статический `musl` без накладных расходов `ld-linux.so`):

```sh
RUSTFLAGS="-C target-cpu=native" cargo build --locked --profile release-max
# На Linux (максимально быстрый старт / noop через статический musl):
RUSTFLAGS="-C target-cpu=native -C target-feature=+crt-static" cargo build --locked --profile release-max --target x86_64-unknown-linux-musl
```
```

### Собственная матрица Cargo

Скопируйте [matrix.toml](matrix.toml) и задайте по одной секции на вариант. Поддерживаются `opt-level`, `lto`, `codegen-units`, `panic` и `strip`. Каждая секция наследует release и собирается в отдельный `target/bench-matrix/<имя>/release/dcr`. Скрипт передаёт переопределения через переменные Cargo только процессу сборки. Изменять Cargo.toml не требуется.

```sh
python benchmarks/bench.py --mode builds --matrix benchmarks/matrix.toml --build --cases tiny c cpp --steps clean noop source
python benchmarks/bench.py --mode builds --matrix benchmarks/matrix.toml --tests cmake:noop native:noop --steady
```

После изменения матрицы снова передайте `--build`. Без него скрипт выбирает файлы по именам и не может проверить, какими флагами они собраны. Файлы должны быть доверенными, так как запускаются для сборки. У каждого варианта сохраняются относительный путь, версия, размер и SHA-256. При сравнении разных машин учитывайте окружение Cargo и содержимое .cargo/config.toml.

## Проверка проектов вручную

В [projects](projects) лежат исходники и файлы правил для всех пяти систем. Повторяющиеся единицы трансляции вынесены в `projects/common`. Флаг `--export` собирает из них самостоятельные каталоги. Для `static` и `shared` он заранее создаёт библиотеку. Каталог каждого выбранного проекта должен быть пустым или отсутствовать.

```sh
python benchmarks/bench.py --export target/check-projects --cases cmake native static shared
root="$PWD"
cd target/check-projects/cmake
"$root/target/release/dcr" build --release --print-artifact-path
cmake -S . -B out -G Ninja -DCMAKE_BUILD_TYPE=Release -DCMAKE_C_FLAGS_RELEASE="-O2 -DNDEBUG"
ninja -C out -j4
./out/bench
```

Для этого примера ожидается 241. Для запуска приложения с локальной .so задайте `LD_LIBRARY_PATH="$PWD/lib"` в каталоге проекта. Для варианта `cmake` перед ручным запуском Make, Ninja или Meson сначала выполните `cmake -S lib -B dep -G Ninja -DCMAKE_BUILD_TYPE=Release` и `ninja -C dep -j4`. В бенчмарке эти команды выполняются автоматически.

## Методика и файлы

Пять раундов по умолчанию. В каждом раунде пары «проект и инструмент» перемешиваются с заданным `--seed`. Для каждой пары используется отдельная временная копия. Параметр `--jobs` ограничивает число доступных логических CPU и параллельность Make и Ninja. Опубликованные замеры сделаны на Linux, CPU 0–3, в tmpfs (/tmp). Для замеров на диске задайте `TMPDIR` на нужной файловой системе. Файловый кеш ОС не очищается.

Время измеряется от запуска команды до завершения всех её процессов. В первый запуск CMake и Meson входит конфигурация, далее вызывается Ninja. Makefile и build.ninja уже подготовлены. Для CMake-библиотеки DCR использует провайдер Ninja, CMake — add_subdirectory, остальные системы сначала обновляют отдельное дерево Ninja. Компиляция готовых .a и .so, создание исходников и проверка вывода исполняемого файла не входят в замер. При неверном результате скрипт прекращает серию.

- `raw.csv` и `environment.json` содержат все замеры и окружение.
- `summary.csv` содержит медианы, диапазоны, места и отношение к лучшему в каждой строке. `ranking.csv` содержит сводный рейтинг.
- `--steady` добавляет к каждому выбранному `noop` две проверки DCR. В рейтинг попадает только первая. Все три доступны в raw.csv и отдельной таблице.
- `index.html`, `results.md` и `benchmark.pdf` представляют одни и те же данные. PDF — одна длинная страница с выделяемым текстом. CSV создаются всегда. Без WeasyPrint передайте `--formats csv html md`.

Индекс — среднее геометрическое отношения медианы инструмента к лучшей медиане в каждом выбранном сценарии. Чем ближе к 1, тем лучше. При равной медиане первое место получает каждый лидер. Сравнение ±5% использует неокруглённые медианы. Для выбора профиля повторите серию на своей машине с типичными для вас задачами. Разница в 1–2% может оказаться шумом.

Повторная генерация из сохранённой полной серии без запуска компиляторов:

```sh
python benchmarks/bench.py --report target/benchmarks/ИМЯ_ПРОГОНА --formats html md pdf
python -m unittest discover -s benchmarks -p 'test_*.py'
```
