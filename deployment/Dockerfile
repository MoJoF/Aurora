# Образ Авроры: аварийный контроллер `aurora-guardian` и основной процесс `aurora`
# (ADR-0005, ADR-0011, docs/07-security/EMERGENCY_STOP_PROTOCOL.md §3).
#
# Сборка из корня репозитория:
#   docker build -f deployment/Dockerfile -t aurora:dev .
# Запуск — deployment/docker-compose.prod.yml (ограничения привилегий, порт только на 127.0.0.1).
#
# Процессы в контейнере:
#   tini (PID 1) → aurora-guardian (root, только CAP_KILL/SETUID/SETGID) → aurora (uid 10001).
# Конфигурация guardian с открытыми ключами владельца монтируется в /etc/aurora-guardian/guardian.toml.

# ---- Сборка ----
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
# Миграции встраиваются в двоичные файлы при компиляции.
COPY storage/migrations storage/migrations
RUN for crate in core owner-auth audit-chain guardian admin secret storage; do \
      mkdir -p $crate/src && echo 'fn main() {}' > $crate/src/main.rs && touch $crate/src/lib.rs; \
    done \
 && cargo build --release --locked -p aurora-core -p aurora-guardian \
 && rm -rf core/src owner-auth/src audit-chain/src guardian/src admin/src secret/src storage/src

COPY core/src core/src
COPY owner-auth/src owner-auth/src
COPY audit-chain/src audit-chain/src
COPY guardian/src guardian/src
COPY admin/src admin/src
COPY secret/src secret/src
COPY storage/src storage/src
# Обновляем время изменения, чтобы cargo пересобрал крейты после заглушек.
RUN find core/src owner-auth/src audit-chain/src guardian/src admin/src secret/src storage/src -name '*.rs' -exec touch {} + \
 && cargo build --release --locked -p aurora-core -p aurora-guardian

# ---- Выполнение ----
FROM debian:trixie-slim AS runtime

# tini — минимальный init: собирает завершившиеся процессы-сироты и передаёт сигналы guardian.
RUN apt-get update \
 && apt-get install -y --no-install-recommends tini \
 && rm -rf /var/lib/apt/lists/*

# Непривилегированный пользователь основного процесса.
RUN groupadd --system --gid 10001 aurora \
 && useradd --system --uid 10001 --gid aurora --no-create-home --shell /usr/sbin/nologin aurora

COPY --from=build /src/target/release/aurora /usr/local/bin/aurora
COPY --from=build /src/target/release/aurora-guardian /usr/local/bin/aurora-guardian
COPY configs/ /etc/aurora/configs/

# Каталог состояния guardian: только root (аварийное состояние, кэш повторов, аварийный журнал).
# Каталог сокета аудита ядра: сокет создаёт guardian, ядро только подключается (ADR-0012).
RUN install -d -m 0700 -o root -g root /var/lib/aurora-guardian \
 && install -d -m 0755 -o root -g root /etc/aurora-guardian \
 && install -d -m 0755 -o root -g root /run/aurora-guardian

# guardian работает от root, чтобы запускать aurora под uid 10001 и завершать её процессы;
# capabilities ограничиваются при запуске контейнера (docker-compose.prod.yml).
USER root
STOPSIGNAL SIGTERM
ENTRYPOINT ["/usr/bin/tini", "--", "/usr/local/bin/aurora-guardian"]
