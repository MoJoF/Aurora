# Образ процесса `aurora` (Aurora Core).
# Сборка из корня репозитория:
#   docker build -f deployment/Dockerfile -t aurora-core:dev .
# Запуск (окружение задаётся явно, значения по умолчанию нет):
#   docker run --rm -e AURORA_ENV=production aurora-core:dev

# ---- Сборка ----
FROM rust:1-slim-trixie AS build
WORKDIR /src

# Сначала только манифесты: зависимости кэшируются отдельным слоем.
COPY Cargo.toml Cargo.lock ./
COPY core/Cargo.toml core/Cargo.toml
RUN mkdir -p core/src \
 && echo 'fn main() {}' > core/src/main.rs \
 && touch core/src/lib.rs \
 && cargo build --release --locked -p aurora-core \
 && rm -rf core/src

COPY core/src core/src
# Обновляем время изменения, чтобы cargo пересобрал крейт после заглушки.
RUN touch core/src/main.rs core/src/lib.rs \
 && cargo build --release --locked -p aurora-core

# ---- Выполнение ----
FROM debian:trixie-slim AS runtime

# Непривилегированный пользователь: процесс не работает от root.
RUN groupadd --system --gid 10001 aurora \
 && useradd --system --uid 10001 --gid aurora --no-create-home --shell /usr/sbin/nologin aurora

COPY --from=build /src/target/release/aurora /usr/local/bin/aurora
COPY configs/ /etc/aurora/configs/

ENV AURORA_CONFIG_DIR=/etc/aurora/configs
USER aurora:aurora

# SIGTERM (по умолчанию для docker stop) запускает штатную остановку.
STOPSIGNAL SIGTERM
ENTRYPOINT ["/usr/local/bin/aurora"]
