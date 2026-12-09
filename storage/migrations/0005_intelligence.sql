-- Журнал обращений к моделям (docs/04-intelligence/AI_GATEWAY_V1.md §10, ADR-0022, ADR-0023).
-- Текст запроса и ответа не хранится: только модель, исход, попытки, токены, стоимость и признаки оценки.
-- Журнал только дополняется: у ядра нет UPDATE и DELETE.

CREATE SCHEMA intelligence;
GRANT USAGE ON SCHEMA intelligence TO aurora_app;

-- Обращение к шлюзу моделей: одна строка на запрос.
CREATE TABLE intelligence.requests (
    request_id        uuid        PRIMARY KEY,
    aurora_id         uuid        NOT NULL REFERENCES identity.aurora (aurora_id),
    recorded_at       timestamptz NOT NULL DEFAULT now(),
    correlation_id    uuid        NOT NULL,
    initiator         text        NOT NULL
        CONSTRAINT requests_initiator_check CHECK (initiator IN ('owner', 'aurora')),
    -- Модель реестра, давшая ответ (или последняя, к которой обращались); нет — ни одна не подошла.
    model_id          text
        CONSTRAINT requests_model_id_check CHECK (model_id ~ '^[a-z0-9._-]{1,64}$'),
    -- Модель по ответу поставщика.
    provider_model    text
        CONSTRAINT requests_provider_model_check CHECK (char_length(provider_model) BETWEEN 1 AND 200),
    outcome           text        NOT NULL
        CONSTRAINT requests_outcome_check CHECK (outcome IN ('ok', 'transient', 'authentication', 'balance',
            'invalid_request', 'protocol', 'no_model')),
    input_cached_tokens   bigint  NOT NULL DEFAULT 0
        CONSTRAINT requests_input_cached_tokens_check CHECK (input_cached_tokens >= 0),
    input_uncached_tokens bigint  NOT NULL DEFAULT 0
        CONSTRAINT requests_input_uncached_tokens_check CHECK (input_uncached_tokens >= 0),
    output_tokens     bigint      NOT NULL DEFAULT 0
        CONSTRAINT requests_output_tokens_check CHECK (output_tokens >= 0),
    reasoning_tokens  bigint      NOT NULL DEFAULT 0
        CONSTRAINT requests_reasoning_tokens_check CHECK (reasoning_tokens >= 0 AND reasoning_tokens <= output_tokens),
    -- Стоимость в миллионных долях единицы валюты, по пиковому тарифу (оценка сверху).
    cost_micro        bigint      NOT NULL DEFAULT 0
        CONSTRAINT requests_cost_micro_check CHECK (cost_micro >= 0),
    currency          text
        CONSTRAINT requests_currency_check CHECK (currency ~ '^[A-Z]{3}$'),
    duration_ms       bigint      NOT NULL
        CONSTRAINT requests_duration_ms_check CHECK (duration_ms >= 0),
    -- Признаки оценки ответа (§7).
    flags             text[]      NOT NULL DEFAULT '{}'
        CONSTRAINT requests_flags_check
        CHECK (flags <@ ARRAY['empty', 'length', 'content_filter', 'model_mismatch']::text[]),
    excluded_personal integer     NOT NULL DEFAULT 0
        CONSTRAINT requests_excluded_personal_check CHECK (excluded_personal >= 0),
    CONSTRAINT requests_ok_check CHECK (
        (outcome = 'ok') = (provider_model IS NOT NULL)
        AND (outcome <> 'ok' OR model_id IS NOT NULL)
    ),
    CONSTRAINT requests_cost_currency_check CHECK (cost_micro = 0 OR currency IS NOT NULL)
);

CREATE INDEX requests_aurora_time_idx ON intelligence.requests (aurora_id, recorded_at);

-- Попытки обращения к моделям в рамках запроса: основная, повторы, резервные.
CREATE TABLE intelligence.attempts (
    request_id  uuid     NOT NULL REFERENCES intelligence.requests (request_id),
    position    smallint NOT NULL
        CONSTRAINT attempts_position_check CHECK (position BETWEEN 1 AND 100),
    model_id    text     NOT NULL
        CONSTRAINT attempts_model_id_check CHECK (model_id ~ '^[a-z0-9._-]{1,64}$'),
    -- Номер попытки к этой модели.
    number      smallint NOT NULL
        CONSTRAINT attempts_number_check CHECK (number BETWEEN 1 AND 100),
    -- Класс ошибки; NULL — успех.
    error       text
        CONSTRAINT attempts_error_check CHECK (error IN ('transient', 'authentication', 'balance',
            'invalid_request', 'protocol')),
    duration_ms bigint   NOT NULL
        CONSTRAINT attempts_duration_ms_check CHECK (duration_ms >= 0),
    PRIMARY KEY (request_id, position)
);

-- Ядро дополняет журнал и читает его; изменить или удалить записи не может.
GRANT SELECT, INSERT ON TABLE intelligence.requests TO aurora_app;
GRANT SELECT, INSERT ON TABLE intelligence.attempts TO aurora_app;
