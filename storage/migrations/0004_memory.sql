-- Память Авроры (docs/03-identity-memory/MEMORY_V1.md §12, ADR-0019, ADR-0020).
-- История изменений подписана ключом Авроры; текущее состояние — в таблицах для поиска и сверяется с историей.
-- Содержание воспоминания хранится только в строке воспоминания: стирание удаляет его, не ломая подписей.

CREATE SCHEMA memory;
GRANT USAGE ON SCHEMA memory TO aurora_app;

-- История изменений памяти: подписанные события с цепочкой хешей.
CREATE TABLE memory.events (
    aurora_id   uuid        NOT NULL REFERENCES identity.aurora (aurora_id),
    seq         bigint      NOT NULL
        CONSTRAINT events_seq_check CHECK (seq >= 1),
    event_id    uuid        NOT NULL
        CONSTRAINT events_event_id_key UNIQUE,
    event_type  text        NOT NULL
        CONSTRAINT events_event_type_check CHECK (event_type ~ '^[a-z]+(\.[a-z_]+)+$'),
    recorded_at timestamptz NOT NULL,
    payload     bytea       NOT NULL
        CONSTRAINT events_payload_check CHECK (octet_length(payload) BETWEEN 1 AND 16384),
    hash        bytea       NOT NULL
        CONSTRAINT events_hash_check CHECK (octet_length(hash) = 32)
        CONSTRAINT events_hash_key UNIQUE,
    signature   bytea       NOT NULL
        CONSTRAINT events_signature_check CHECK (octet_length(signature) = 64),
    PRIMARY KEY (aurora_id, seq)
);

-- Последнее событие истории: одна строка на идентичность.
CREATE TABLE memory.head (
    aurora_id uuid   PRIMARY KEY REFERENCES identity.aurora (aurora_id),
    head_seq  bigint NOT NULL
        CONSTRAINT head_head_seq_check CHECK (head_seq >= 1),
    head_hash bytea  NOT NULL
        CONSTRAINT head_head_hash_check CHECK (octet_length(head_hash) = 32),
    version   bigint NOT NULL DEFAULT 1
        CONSTRAINT head_version_check CHECK (version >= 1)
);

-- Текущее состояние воспоминаний.
CREATE TABLE memory.records (
    record_id    uuid        PRIMARY KEY,
    aurora_id    uuid        NOT NULL REFERENCES identity.aurora (aurora_id),
    recorded_seq bigint      NOT NULL
        CONSTRAINT records_recorded_seq_check CHECK (recorded_seq >= 1),
    recorded_at  timestamptz NOT NULL,
    kind         text        NOT NULL
        CONSTRAINT records_kind_check CHECK (kind IN ('episode', 'fact', 'summary')),
    status       text        NOT NULL
        CONSTRAINT records_status_check
        CHECK (status IN ('active', 'archived', 'forgotten', 'superseded', 'erased')),
    source       text        NOT NULL
        CONSTRAINT records_source_check
        CHECK (source IN ('owner', 'aurora', 'model', 'external', 'consolidation')),
    basis        text        NOT NULL
        CONSTRAINT records_basis_check
        CHECK (basis IN ('confirmed', 'reported', 'inferred', 'hypothesis', 'generated')),
    confidence   smallint
        CONSTRAINT records_confidence_check CHECK (confidence BETWEEN 0 AND 100),
    importance   smallint    NOT NULL
        CONSTRAINT records_importance_check CHECK (importance BETWEEN 0 AND 100),
    sensitivity  text        NOT NULL
        CONSTRAINT records_sensitivity_check CHECK (sensitivity IN ('normal', 'personal')),
    occurred_at  timestamptz,
    ended_at     timestamptz,
    supersedes   uuid        REFERENCES memory.records (record_id),
    sources      uuid[]      NOT NULL DEFAULT '{}',
    content_hash bytea       NOT NULL
        CONSTRAINT records_content_hash_check CHECK (octet_length(content_hash) = 32),
    -- Содержание (MEMORY_V1.md §2.1); у стёртого воспоминания — пусто.
    nonce        bytea
        CONSTRAINT records_nonce_check CHECK (octet_length(nonce) = 16),
    summary      text
        CONSTRAINT records_summary_check CHECK (char_length(summary) BETWEEN 1 AND 500),
    details      text
        CONSTRAINT records_details_check CHECK (char_length(details) <= 8000),
    subject      text
        CONSTRAINT records_subject_check CHECK (subject ~ '^[a-z0-9-]{1,64}$'),
    attribute    text
        CONSTRAINT records_attribute_check CHECK (attribute ~ '^[a-z0-9-]{1,64}$'),
    value        text
        CONSTRAINT records_value_check CHECK (char_length(value) <= 500),
    participants text[],
    source_ref   text
        CONSTRAINT records_source_ref_check CHECK (char_length(source_ref) <= 500),
    -- Ключ дубликата: хеш нормализованного содержания без nonce (MEMORY_V1.md §6.1).
    dedup_hash   bytea
        CONSTRAINT records_dedup_hash_check CHECK (octet_length(dedup_hash) = 32),
    search       tsvector GENERATED ALWAYS AS (
        to_tsvector('russian'::regconfig,
            coalesce(summary, '') || ' ' || coalesce(details, '') || ' ' || coalesce(value, ''))
    ) STORED,
    version      bigint      NOT NULL DEFAULT 1
        CONSTRAINT records_version_check CHECK (version >= 1),
    CONSTRAINT records_content_check CHECK (
        (status = 'erased' AND nonce IS NULL AND summary IS NULL AND details IS NULL AND subject IS NULL
            AND attribute IS NULL AND value IS NULL AND participants IS NULL AND source_ref IS NULL
            AND dedup_hash IS NULL)
        OR (status <> 'erased' AND nonce IS NOT NULL AND summary IS NOT NULL AND details IS NOT NULL
            AND participants IS NOT NULL AND dedup_hash IS NOT NULL)
    ),
    CONSTRAINT records_property_check CHECK ((subject IS NULL) = (attribute IS NULL)),
    CONSTRAINT records_value_property_check CHECK (value IS NULL OR subject IS NOT NULL),
    CONSTRAINT records_episode_check CHECK ((kind = 'episode') = (occurred_at IS NOT NULL)),
    CONSTRAINT records_ended_check CHECK (ended_at IS NULL OR (occurred_at IS NOT NULL AND ended_at >= occurred_at)),
    CONSTRAINT records_sources_check CHECK ((kind = 'summary') = (cardinality(sources) BETWEEN 1 AND 100)),
    CONSTRAINT records_consolidation_check CHECK ((kind = 'summary') = (source = 'consolidation')),
    CONSTRAINT records_supersedes_check CHECK (supersedes IS NULL OR supersedes <> record_id)
);

CREATE INDEX records_aurora_status_idx ON memory.records (aurora_id, status);
CREATE INDEX records_search_idx ON memory.records USING gin (search);
CREATE INDEX records_property_idx ON memory.records (aurora_id, subject, attribute)
    WHERE subject IS NOT NULL;
CREATE INDEX records_time_idx ON memory.records (aurora_id, (coalesce(occurred_at, recorded_at)));
-- Одно действующее воспоминание на ключ дубликата.
CREATE UNIQUE INDEX records_active_dedup_key ON memory.records (aurora_id, dedup_hash)
    WHERE status = 'active';

-- Связи между воспоминаниями. В версии 1 не удаляются.
CREATE TABLE memory.links (
    link_id     uuid        PRIMARY KEY,
    aurora_id   uuid        NOT NULL REFERENCES identity.aurora (aurora_id),
    from_id     uuid        NOT NULL REFERENCES memory.records (record_id),
    to_id       uuid        NOT NULL REFERENCES memory.records (record_id),
    link_type   text        NOT NULL
        CONSTRAINT links_link_type_check
        CHECK (link_type IN ('related-to', 'follows', 'caused', 'part-of', 'supports', 'contradicts', 'based-on')),
    created_seq bigint      NOT NULL
        CONSTRAINT links_created_seq_check CHECK (created_seq >= 1),
    CONSTRAINT links_self_check CHECK (from_id <> to_id),
    CONSTRAINT links_unique_key UNIQUE (from_id, to_id, link_type)
);

CREATE INDEX links_to_idx ON memory.links (to_id);

-- Ядро дополняет историю и связи, добавляет воспоминания и меняет только их состояние и содержание
-- (стирание). Удалить строки или переписать историю не может; подмена строк обнаруживается проверкой.
GRANT SELECT, INSERT ON TABLE memory.events TO aurora_app;
GRANT SELECT, INSERT ON TABLE memory.head TO aurora_app;
GRANT UPDATE (head_seq, head_hash, version) ON TABLE memory.head TO aurora_app;
GRANT SELECT, INSERT ON TABLE memory.records TO aurora_app;
GRANT UPDATE (status, nonce, summary, details, subject, attribute, value, participants, source_ref,
    dedup_hash, version) ON TABLE memory.records TO aurora_app;
GRANT SELECT, INSERT ON TABLE memory.links TO aurora_app;
