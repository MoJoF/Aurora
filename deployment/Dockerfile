# Образы Авроры (сборка из корня репозитория):
#   docker build -f deployment/Dockerfile -t aurora:dev .                          — ядро и guardian
#   docker build -f deployment/Dockerfile --target backup -t aurora-backup:dev .   — резервирование
#
# Образ ядра: аварийный контроллер `aurora-guardian` и основной процесс `aurora`
# (ADR-0005, ADR-0011, docs/07-security/EMERGENCY_STOP_PROTOCOL.md §3).
# Запуск — deployment/docker-compose.prod.yml (ограничения привилегий, порт только на 127.0.0.1).
#
# Процессы в контейнере:
#   tini (PID 1) → aurora-guardian (root, только CAP_KILL/SETUID/SETGID) → aurora (uid 10001).
# Конфигурация guardian с открытыми ключами владельца монтируется в /etc/aurora-guardian/guardian.toml.

# ---- Страница веб-канала (COMMUNICATION_V1.md §8.1, TASK-0087) ----
# TypeScript без фреймворка: отдельная стадия, в образ попадает только собранная оболочка.
FROM node:24-alpine AS ui
WORKDIR /ui
RUN npm install --global --no-audit --no-fund typescript@5.9.3
COPY web/ui/tsconfig.json web/ui/build.mjs ./
COPY web/ui/src src
COPY web/ui/index.html web/ui/styles.css web/ui/manifest.webmanifest web/ui/sw.js ./
COPY web/ui/icons icons
RUN node build.mjs && tsc

# ---- Сборка ядра и адаптера ----
FROM rust:1-slim-trixie AS build
WORKDIR /src

# Сначала только манифесты: зависимости кэшируются отдельным слоем.
COPY Cargo.toml Cargo.lock ./
COPY core/Cargo.toml core/Cargo.toml
COPY owner-auth/Cargo.toml owner-auth/Cargo.toml
COPY audit-chain/Cargo.toml audit-chain/Cargo.toml
COPY guardian/Cargo.toml guardian/Cargo.toml
COPY admin/Cargo.toml admin/Cargo.toml
COPY secret/Cargo.toml secret/Cargo.toml
COPY storage/Cargo.toml storage/Cargo.toml
COPY identity/Cargo.toml identity/Cargo.toml
COPY personality/Cargo.toml personality/Cargo.toml
COPY memory/Cargo.toml memory/Cargo.toml
COPY ai/Cargo.toml ai/Cargo.toml
COPY backup/Cargo.toml backup/Cargo.toml
COPY web/Cargo.toml web/Cargo.toml
# Миграции встраиваются в двоичные файлы при компиляции.
COPY storage/migrations storage/migrations
RUN for crate in core owner-auth audit-chain guardian admin secret storage identity personality memory ai backup web; do \
      mkdir -p $crate/src && echo 'fn main() {}' > $crate/src/main.rs && touch $crate/src/lib.rs; \
    done \
 && cargo build --release --locked -p aurora-core -p aurora-guardian -p aurora-backup -p aurora-web \
  && rm -rf core/src owner-auth/src audit-chain/src guardian/src admin/src secret/src storage/src identity/src personality/src memory/src ai/src backup/src web/src

COPY core/src core/src
COPY owner-auth/src owner-auth/src
COPY audit-chain/src audit-chain/src
COPY guardian/src guardian/src
COPY admin/src admin/src
COPY secret/src secret/src
COPY storage/src storage/src
COPY identity/src identity/src
COPY personality/src personality/src
COPY memory/src memory/src
COPY ai/src ai/src
# Начальный профиль личности встраивается в ядро при компиляции (PERSONALITY_V1.md §3).
COPY personality/profiles personality/profiles
COPY backup/src backup/src
COPY web/src web/src
# Обновляем время изменения, чтобы cargo пересобрал крейты после заглушек.
RUN find core/src owner-auth/src audit-chain/src guardian/src admin/src secret/src storage/src identity/src personality/src memory/src ai/src backup/src web/src -name '*.rs' -exec touch {} + \
  && cargo build --release --locked -p aurora-core -p aurora-guardian -p aurora-backup -p aurora-web

# ---- Резервирование (STORAGE_V1.md §6, ADR-0013) ----
# Программы PostgreSQL той же основной версии, что и сервер: pg_dump, pg_restore и временный экземпляр
# для проверки копий. Процесс работает от пользователя postgres, без доступа к данным ядра и guardian.
FROM postgres:18-trixie AS backup
COPY --from=build /src/target/release/aurora-backup /usr/local/bin/aurora-backup
RUN install -d -m 0700 -o postgres -g postgres /var/lib/aurora-backup
ENV AURORA_BACKUP_DIR=/var/lib/aurora-backup
USER postgres
STOPSIGNAL SIGTERM
ENTRYPOINT ["/usr/local/bin/aurora-backup"]
CMD ["serve"]

# ---- Ядро и guardian (образ по умолчанию: последняя стадия) ----
FROM debian:trixie-slim AS runtime

# tini — минимальный init: собирает завершившиеся процессы-сироты и передаёт сигналы guardian.
# ca-certificates — корневые сертификаты для TLS к поставщику модели (AI_GATEWAY_V1.md, ADR-0023).
RUN apt-get update \
 && apt-get install -y --no-install-recommends tini ca-certificates \
 && rm -rf /var/lib/apt/lists/*

# Непривилегированный пользователь основного процесса.
RUN groupadd --system --gid 10001 aurora \
 && useradd --system --uid 10001 --gid aurora --no-create-home --shell /usr/sbin/nologin aurora

COPY --from=build /src/target/release/aurora /usr/local/bin/aurora
COPY --from=build /src/target/release/aurora-guardian /usr/local/bin/aurora-guardian
# Адаптер веб-канала — отдельный процесс того же образа без ключей Авроры и модели (ADR-0025).
COPY --from=build /src/target/release/aurora-web /usr/local/bin/aurora-web
COPY configs/ /etc/aurora/configs/

# Каталог состояния guardian: только root (аварийное состояние, кэш повторов, аварийный журнал).
# Каталог сокета аудита ядра: сокет создаёт guardian, ядро только подключается (ADR-0012).
RUN install -d -m 0700 -o root -g root /var/lib/aurora-guardian \
 && install -d -m 0755 -o root -g root /etc/aurora-guardian \
 && install -d -m 0755 -o root -g root /run/aurora-guardian \
 && install -d -m 0755 -o root -g root /usr/share/aurora-web/ui

# Собранная страница чата (TASK-0087): отдаёт адаптер, служба web.
COPY --from=ui /ui/dist/ /usr/share/aurora-web/ui/

# guardian работает от root, чтобы запускать aurora под uid 10001 и завершать её процессы;
# capabilities ограничиваются при запуске контейнера (docker-compose.prod.yml).
USER root
STOPSIGNAL SIGTERM
ENTRYPOINT ["/usr/bin/tini", "--", "/usr/local/bin/aurora-guardian"]
