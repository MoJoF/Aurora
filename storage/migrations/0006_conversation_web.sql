-- Канал общения первой версии (docs/05-world-interaction/COMMUNICATION_V1.md §4, §7, §9; ADR-0024, ADR-0025).
--
-- conversation — диалоги, сообщения и уведомления; пишет только ядро (aurora_app).
-- web — учётные данные владельца, сессии, попытки входа, подписки на уведомления; пишет только адаптер
-- веб-канала (aurora_web). Адаптеру не выдаётся доступ ни к одной другой схеме: данные Авроры он получает
-- только через внутренний API ядра.

DO $$
BEGIN
    BEGIN
        CREATE ROLE aurora_web NOLOGIN;
    EXCEPTION WHEN duplicate_object THEN
        NULL;
    END;
END
$$;

-- Адаптер сверяет версию схемы при запуске (STORAGE_V1.md §5).
GRANT SELECT ON TABLE public._sqlx_migrations TO aurora_web;

-- ---------------------------------------------------------------------------------------------------------
-- Диалоги
-- ---------------------------------------------------------------------------------------------------------

CREATE SCHEMA conversation;
GRANT USAGE ON SCHEMA conversation TO aurora_app;

CREATE TABLE conversation.conversations (
    conversation_id uuid        PRIMARY KEY,
    aurora_id       uuid        NOT NULL REFERENCES identity.aurora (aurora_id),
    channel         text        NOT NULL
        CONSTRAINT conversations_channel_check CHECK (channel IN ('web')),
    title           text
        CONSTRAINT conversations_title_check CHECK (char_length(title) BETWEEN 1 AND 200),
    created_at      timestamptz NOT NULL DEFAULT now(),
    last_message_at timestamptz NOT NULL DEFAULT now()
);

CREATE INDEX conversations_aurora_idx ON conversation.conversations (aurora_id, conversation_id);

CREATE TABLE conversation.messages (
    message_id        uuid        PRIMARY KEY,
    conversation_id   uuid        NOT NULL REFERENCES conversation.conversations (conversation_id)
        ON DELETE CASCADE,
    -- Порядок в диалоге, с 1.
    seq               integer     NOT NULL
        CONSTRAINT messages_seq_check CHECK (seq >= 1),
    author            text        NOT NULL
        CONSTRAINT messages_author_check CHECK (author IN ('owner', 'aurora')),
    text              text        NOT NULL,
    created_at        timestamptz NOT NULL DEFAULT now(),
    -- Только у сообщения владельца: ключ идемпотентности и состояние ответа.
    client_message_id uuid,
    reply             text
        CONSTRAINT messages_reply_check CHECK (reply IN ('pending', 'answered', 'failed')),
    -- Обращение к модели: у ответа Авроры — обязательно, у неотвеченного сообщения владельца — если было.
    request_id        uuid        REFERENCES intelligence.requests (request_id),
    CONSTRAINT messages_seq_unique UNIQUE (conversation_id, seq),
    CONSTRAINT messages_client_unique UNIQUE (conversation_id, client_message_id),
    CONSTRAINT messages_owner_check CHECK (
        (author = 'owner') = (reply IS NOT NULL)
        AND (author = 'owner') = (client_message_id IS NOT NULL)
    ),
    CONSTRAINT messages_request_check CHECK (
        CASE author
            WHEN 'aurora' THEN request_id IS NOT NULL
            ELSE request_id IS NULL OR reply = 'failed'
        END
    ),
    CONSTRAINT messages_text_check CHECK (
        CASE author
            WHEN 'owner' THEN char_length(text) BETWEEN 1 AND 32000
            ELSE char_length(text) BETWEEN 0 AND 200000
        END
    )
);

-- В одном диалоге Аврора отвечает по очереди: не больше одного сообщения в ожидании ответа.
CREATE UNIQUE INDEX messages_one_pending_idx ON conversation.messages (conversation_id)
    WHERE reply = 'pending';
CREATE INDEX messages_pending_idx ON conversation.messages (reply) WHERE reply = 'pending';

-- Уведомления владельцу (§9): только вид и ссылка, без текста сообщений.
CREATE TABLE conversation.notifications (
    notification_id bigint      GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    aurora_id       uuid        NOT NULL REFERENCES identity.aurora (aurora_id),
    kind            text        NOT NULL
        CONSTRAINT notifications_kind_check CHECK (kind IN ('reply', 'model_balance',
            'model_authentication', 'model_unavailable')),
    importance      text        NOT NULL
        CONSTRAINT notifications_importance_check CHECK (importance IN ('normal', 'important')),
    conversation_id uuid        REFERENCES conversation.conversations (conversation_id) ON DELETE SET NULL,
    created_at      timestamptz NOT NULL DEFAULT now()
);

-- Ядро ведёт диалоги: удаление — по команде владельца (§6), изменение — заголовок, время, состояние ответа.
GRANT SELECT, INSERT, UPDATE, DELETE ON TABLE conversation.conversations TO aurora_app;
GRANT SELECT, INSERT, UPDATE ON TABLE conversation.messages TO aurora_app;
GRANT SELECT, INSERT ON TABLE conversation.notifications TO aurora_app;

-- ---------------------------------------------------------------------------------------------------------
-- Адаптер веб-канала
-- ---------------------------------------------------------------------------------------------------------

CREATE SCHEMA web;
GRANT USAGE ON SCHEMA web TO aurora_web;

-- Учётные данные владельца: одна строка.
CREATE TABLE web.owner (
    id               smallint    PRIMARY KEY DEFAULT 1
        CONSTRAINT owner_single_check CHECK (id = 1),
    -- Хеш пароля Argon2id в формате PHC.
    password_hash    text        NOT NULL
        CONSTRAINT owner_password_hash_check CHECK (password_hash LIKE '$argon2id$%'),
    -- Секрет TOTP, зашифрованный ключом из секрет-файла: nonce || шифротекст.
    totp_secret      bytea       NOT NULL
        CONSTRAINT owner_totp_secret_check CHECK (octet_length(totp_secret) BETWEEN 40 AND 200),
    -- Вход разрешён после подтверждения первого кода (`aurora-web owner init`).
    totp_confirmed   boolean     NOT NULL DEFAULT false,
    -- Последний принятый шаг TOTP: каждый код принимается один раз.
    totp_last_step   bigint      NOT NULL DEFAULT 0,
    -- Попытки входа: неудачи подряд и блокировка (§7).
    failures         integer     NOT NULL DEFAULT 0
        CONSTRAINT owner_failures_check CHECK (failures >= 0),
    locked_until     timestamptz,
    updated_at       timestamptz NOT NULL DEFAULT now()
);

-- Сессии: хранится только SHA-256 токена.
CREATE TABLE web.sessions (
    token_hash   bytea       PRIMARY KEY
        CONSTRAINT sessions_token_hash_check CHECK (octet_length(token_hash) = 32),
    created_at   timestamptz NOT NULL,
    last_seen_at timestamptz NOT NULL,
    expires_at   timestamptz NOT NULL,
    user_agent   text
        CONSTRAINT sessions_user_agent_check CHECK (char_length(user_agent) <= 300),
    CONSTRAINT sessions_time_check CHECK (created_at <= last_seen_at AND last_seen_at <= expires_at)
);

-- События входа и сессий (аудит адаптера): только дополняется.
CREATE TABLE web.auth_events (
    event_id    bigint      GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    recorded_at timestamptz NOT NULL DEFAULT now(),
    event       text        NOT NULL
        CONSTRAINT auth_events_event_check CHECK (event IN ('login_ok', 'login_failed', 'login_locked',
            'logout', 'sessions_revoked', 'owner_init', 'owner_reset', 'totp_confirmed')),
    address     text
        CONSTRAINT auth_events_address_check CHECK (char_length(address) <= 100),
    user_agent  text
        CONSTRAINT auth_events_user_agent_check CHECK (char_length(user_agent) <= 300)
);

-- Подписки на уведомления Web Push (§9).
CREATE TABLE web.push_subscriptions (
    subscription_id uuid        PRIMARY KEY,
    endpoint        text        NOT NULL UNIQUE
        CONSTRAINT push_endpoint_check CHECK (endpoint LIKE 'https://%' AND char_length(endpoint) <= 2000),
    p256dh          bytea       NOT NULL
        CONSTRAINT push_p256dh_check CHECK (octet_length(p256dh) = 65),
    auth            bytea       NOT NULL
        CONSTRAINT push_auth_check CHECK (octet_length(auth) = 16),
    user_agent      text
        CONSTRAINT push_user_agent_check CHECK (char_length(user_agent) <= 300),
    created_at      timestamptz NOT NULL DEFAULT now()
);

-- Номер последнего доставленного уведомления ядра: одна строка.
CREATE TABLE web.delivery (
    id                smallint PRIMARY KEY DEFAULT 1
        CONSTRAINT delivery_single_check CHECK (id = 1),
    last_notification bigint   NOT NULL DEFAULT 0
        CONSTRAINT delivery_last_check CHECK (last_notification >= 0)
);
INSERT INTO web.delivery (id, last_notification) VALUES (1, 0);

GRANT SELECT, INSERT, UPDATE, DELETE ON TABLE web.owner TO aurora_web;
GRANT SELECT, INSERT, UPDATE, DELETE ON TABLE web.sessions TO aurora_web;
GRANT SELECT, INSERT ON TABLE web.auth_events TO aurora_web;
GRANT SELECT, INSERT, UPDATE, DELETE ON TABLE web.push_subscriptions TO aurora_web;
GRANT SELECT, UPDATE ON TABLE web.delivery TO aurora_web;
