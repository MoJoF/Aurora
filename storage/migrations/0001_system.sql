-- Начальная схема (docs/08-infrastructure/STORAGE_V1.md §2, §3).
--
-- Роли создаются без права входа: пароль и право входа задаёт владелец (`aurora-backup provision-roles`).
-- Роли общие для всего сервера PostgreSQL, поэтому создание терпит уже существующую роль.
DO $$
BEGIN
    BEGIN
        CREATE ROLE aurora_app NOLOGIN;
    EXCEPTION WHEN duplicate_object THEN
        NULL;
    END;
    BEGIN
        CREATE ROLE aurora_backup NOLOGIN;
    EXCEPTION WHEN duplicate_object THEN
        NULL;
    END;
END
$$;

-- Резервирование только читает.
GRANT pg_read_all_data TO aurora_backup;

-- Никто, кроме администратора, не создаёт объекты в общей схеме.
REVOKE CREATE ON SCHEMA public FROM PUBLIC;

-- Ядро сверяет применённые миграции при запуске (STORAGE_V1.md §5).
GRANT SELECT ON TABLE public._sqlx_migrations TO aurora_app;

CREATE SCHEMA system;
GRANT USAGE ON SCHEMA system TO aurora_app;

-- Технический экземпляр Авроры: каждый запуск ядра (DATA_MODELS.md §5.4).
CREATE TABLE system.instances (
    id           uuid        PRIMARY KEY,
    environment  text        NOT NULL
        CONSTRAINT instances_environment_check
        CHECK (environment IN ('development', 'test', 'staging', 'production')),
    node         text        NOT NULL
        CONSTRAINT instances_node_check
        CHECK (node ~ '^[A-Za-z0-9._-]{1,64}$'),
    core_version text        NOT NULL
        CONSTRAINT instances_core_version_check
        CHECK (char_length(core_version) BETWEEN 1 AND 64),
    status       text        NOT NULL
        CONSTRAINT instances_status_check
        CHECK (status IN ('running', 'stopped')),
    started_at   timestamptz NOT NULL DEFAULT now(),
    last_seen_at timestamptz NOT NULL DEFAULT now(),
    stopped_at   timestamptz,
    version      bigint      NOT NULL DEFAULT 1
        CONSTRAINT instances_version_check
        CHECK (version >= 1),
    CONSTRAINT instances_stopped_check
        CHECK ((status = 'stopped') = (stopped_at IS NOT NULL))
);

-- Ядро добавляет и изменяет записи, но не удаляет их.
GRANT SELECT, INSERT, UPDATE ON TABLE system.instances TO aurora_app;
