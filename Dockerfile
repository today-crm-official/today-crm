# Из этого файла собираются четыре образа:
#   docker build .                     CRM: программа на Rust, интерфейс и служебные команды, Node внутри нет
#   docker build --target bundle .     CRM и коннектор Telegram вместе: этот образ публикует release.yml
#   docker build --target telegram .   только коннектор Telegram, он остаётся на Node (основа моста облака)
#   docker build --target demo .       CRM, Node и скрипты: публичное демо, окно отчётов, нагрузка
# Готовую программу можно взять из другого образа, где она лежит в корне: --build-arg CRM_BIN=<образ>
# Обычной установке сборка не нужна: compose.yaml берёт готовый образ выпуска, из исходников собирает compose.build.yaml
ARG CRM_BIN=crm-build

# Базовые образы закреплены по digest (согласовано с проверкой безопасности)
FROM node:24-bookworm-slim@sha256:dc26ae92c9fb15cf6b1d63e20f0944b2efe0f115b20e00be48fb23fceb061c54 AS dependencies

WORKDIR /app
# сборочные скрипты пакетов не запускаются: ничего не компилируется и не качается мимо npm
COPY package.json package-lock.json ./
RUN npm ci --ignore-scripts --no-audit --no-fund

FROM dependencies AS telegram-build
COPY connectors/telegram/package.json connectors/telegram/package-lock.json ./connectors/telegram/
RUN npm ci --prefix connectors/telegram --ignore-scripts --no-audit --no-fund
COPY connectors/telegram/*.ts connectors/telegram/runtime.mjs connectors/telegram/tsconfig.json ./connectors/telegram/
COPY connectors/telegram/build ./connectors/telegram/build
RUN npm run build:telegram
# в рабочий образ идут только пакеты самого коннектора, без типов
RUN npm prune --prefix connectors/telegram --omit=dev --ignore-scripts --no-audit --no-fund

FROM dependencies AS build
# параметры сборки интерфейса; объявлены после npm ci, чтобы смена пути или демо-признака не сбрасывала слой зависимостей
ARG TODAY_CRM_BASE_PATH=/
ARG VITE_PUBLIC_DEMO=0
ENV TODAY_CRM_BASE_PATH=${TODAY_CRM_BASE_PATH} VITE_PUBLIC_DEMO=${VITE_PUBLIC_DEMO}
COPY src ./src
COPY public ./public
COPY index.html embed-reports.html tsconfig.json vite.config.js vite.embed.config.js ./
RUN npm run build

# Программа CRM. Тот же Debian 12, что у рабочего образа: версия glibc совпадает
FROM rust:1.100.0-bookworm@sha256:75d26c23c24cc6ea1cdabf0714a6bff8fd7bf3248716043fd7ae86dac7f41b94 AS crm-build
WORKDIR /work/rust
# rust-toolchain.toml просит ещё rustfmt и clippy: для сборки они не нужны, rustup стал бы качать их из сети
ENV RUSTUP_TOOLCHAIN=1.100.0
# Проверке в CI размер и скорость не важны: LTO=off и 16 частей собираются заметно быстрее
ARG CARGO_PROFILE_RELEASE_LTO=thin
ARG CARGO_PROFILE_RELEASE_CODEGEN_UNITS=1
COPY rust ./
# Зависимости остаются в кэше сборки между выпусками. Свои крейты пересобираем всегда: Cargo сверяет время файлов,
# а у исходников из git archive или прежнего коммита оно старше кэша, и в образ попала бы прошлая программа
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,id=today-crm-target,target=/target,sharing=locked \
    export CARGO_TARGET_DIR="/target/$(uname -m)" \
    && find crates -name '*.rs' -exec touch {} + \
    && cargo build --release --locked -p crm-server \
    && cp "$CARGO_TARGET_DIR/release/today-crm-server" /

FROM ${CRM_BIN} AS crm-bin

# Коннектор Telegram: отдельный контейнер рядом с CRM (compose.telegram.yaml) или мост облака
# (node connectors/telegram/cloud.mjs). Образ свой: ради него Node не нужен в образе CRM
FROM node:24-bookworm-slim@sha256:dc26ae92c9fb15cf6b1d63e20f0944b2efe0f115b20e00be48fb23fceb061c54 AS telegram
WORKDIR /app
ENV NODE_ENV=production
RUN apt-get update && apt-get install -y --no-install-recommends libjemalloc2=5.3.0-1 \
    && ln -s "$(ls /usr/lib/*-linux-gnu/libjemalloc.so.2)" /usr/local/lib/libjemalloc.so.2 \
    && test -e /usr/local/lib/libjemalloc.so.2 \
    && rm -rf /var/lib/apt/lists/*
ENV LD_PRELOAD=/usr/local/lib/libjemalloc.so.2 MALLOC_ARENA_MAX=2 MALLOC_MMAP_THRESHOLD_=131072
COPY LICENSE NOTICE ./
COPY --from=telegram-build --chown=node:node /app/connectors/telegram/node_modules ./connectors/telegram/node_modules
COPY --chown=node:node connectors/telegram/*.mjs connectors/telegram/package.json ./connectors/telegram/
COPY --from=telegram-build --chown=node:node /app/connectors/telegram/dist ./connectors/telegram/dist
# Импорт без сети и поддержки TypeScript проверяет именно содержимое рабочего образа.
RUN --network=none node --no-experimental-strip-types --input-type=module -e "import './connectors/telegram/serve.mjs'; import './connectors/telegram/cloud.mjs'"
# /app/telegram-data — том коннектора: его база и ключ, отдельно от данных CRM
RUN mkdir -p /app/telegram-data && chown node:node /app/telegram-data && chmod 0700 /app/telegram-data
USER node
CMD ["node", "connectors/telegram/serve.mjs"]

# CRM
FROM debian:bookworm-slim@sha256:8fc23199a66929a35c183c2592c022cd5a99f07fd512fc0e1b9cee4b7329fe2c AS crm
ARG VITE_PUBLIC_DEMO=0
WORKDIR /app
ENV VITE_PUBLIC_DEMO=${VITE_PUBLIC_DEMO} \
    NODE_ENV=production \
    PORT=3001 \
    HOST=0.0.0.0 \
    UPLOAD_DIR=/app/data/uploads \
    DATABASE_PATH=/app/data/today-crm.db
# Хозяин файлов — node с номером 1000, как в образе Node: тома прежних установок подходят без смены владельца.
# Часовые пояса нужны SQLite (localtime), корневые сертификаты уже внутри программы
RUN groupadd --gid 1000 node && useradd --uid 1000 --gid node --shell /bin/bash --create-home node \
    && apt-get update && apt-get install -y --no-install-recommends libjemalloc2=5.3.0-1 tzdata \
    && ln -s "$(ls /usr/lib/*-linux-gnu/libjemalloc.so.2)" /usr/local/lib/libjemalloc.so.2 \
    && test -e /usr/local/lib/libjemalloc.so.2 \
    && rm -rf /var/lib/apt/lists/*
ENV LD_PRELOAD=/usr/local/lib/libjemalloc.so.2 MALLOC_ARENA_MAX=2 MALLOC_MMAP_THRESHOLD_=131072
COPY LICENSE NOTICE package.json ./
COPY --from=build /app/dist ./dist
# демо-записи звонков и фото переписки (deploy/demo/…, меньше 1 МБ) отдаются только в образе демо
COPY deploy/demo ./deploy/demo
COPY --from=crm-bin /today-crm-server /usr/local/bin/today-crm-server
# прежние вызовы «node scripts/backup.mjs …» от обновлятора и из cron
COPY deploy/image/node.sh /usr/local/bin/node
RUN ln -s node /usr/local/bin/npm && today-crm-server help > /dev/null
# /app/updater — общая папка с обновлятором (docs/UPDATES.md): том берёт хозяина отсюда, CRM кладёт туда заявку
RUN mkdir -p /app/data /app/backups /app/updater && chown node:node /app/data /app/backups /app/updater
# коммит выпуска — в «Настройки → Обновления» рядом с номером версии
ARG TODAY_CRM_COMMIT=
ENV TODAY_CRM_COMMIT=${TODAY_CRM_COMMIT}
USER node
EXPOSE 3001
HEALTHCHECK --start-period=10s --interval=30s --timeout=5s CMD ["today-crm-server", "healthcheck"]
CMD ["today-crm-server"]

# CRM и коннектор Telegram в одном образе. Обновлятор перезапускает оба контейнера на образе CRM, и обновлятор выпуска
# 0.4.1 умеет только так: с отдельным образом Telegram пропал бы после нажатия «Обновить». Node запускает
# лишь команды коннектора (deploy/image/node.sh), сама CRM им не пользуется и памяти на него не тратит
FROM crm AS bundle
COPY --from=telegram /usr/local/bin/node /usr/local/lib/today-crm/node
COPY --from=telegram --chown=node:node /app/connectors ./connectors
# /app/telegram-data — том коннектора: хозяина и права он берёт отсюда
COPY --from=telegram --chown=node:node --chmod=0700 /app/telegram-data ./telegram-data
RUN --network=none node -e "import('./connectors/telegram/serve.mjs')"

# Публичное демо, окно отчётов и скрипты нагрузки: они на Node и запускают ту же программу CRM. Пакеты npm им не нужны.
# Демо собирают с --build-arg VITE_PUBLIC_DEMO=1: без этого признака scripts/public-demo.mjs не стартует
FROM crm AS demo
COPY --from=dependencies /usr/local/bin/node /usr/local/bin/node
COPY scripts ./scripts
RUN --network=none node -e "import('./scripts/lib/crm.mjs')"
CMD ["node", "scripts/public-demo.mjs"]

# Последняя стадия — то, что собирает docker build . без указания цели
FROM crm
