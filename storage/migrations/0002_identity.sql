-- Идентичность Авроры (docs/03-identity-memory/IDENTITY_V1.md §10, ADR-0015, ADR-0016).

CREATE SCHEMA identity;
GRANT USAGE ON SCHEMA identity TO aurora_app;

-- Постоянная идентичность: ровно одна строка.
CREATE TABLE identity.aurora (
    aurora_id        uuid        PRIMARY KEY,
    singleton        boolean     NOT NULL DEFAULT true
        CONSTRAINT aurora_singleton_check CHECK (singleton)
        CONSTRAINT aurora_singleton_key UNIQUE,
    official_name    text        NOT NULL
        CONSTRAINT aurora_official_name_check
        CHECK (char_length(official_name) BETWEEN 1 AND 64),
    created_at       timestamptz NOT NULL,
    identity_version bigint      NOT NULL
        CONSTRAINT aurora_identity_version_check CHECK (identity_version >= 1),
    key_version      integer     NOT NULL
        CONSTRAINT aurora_key_version_check CHECK (key_version >= 1),
    head_seq         bigint      NOT NULL
        CONSTRAINT aurora_head_seq_check CHECK (head_seq >= 1),
    head_hash        bytea       NOT NULL
        CONSTRAINT aurora_head_hash_check CHECK (octet_length(head_hash) = 32),
    version          bigint      NOT NULL DEFAULT 1
        CONSTRAINT aurora_version_check CHECK (version >= 1)
);

-- История: подписанные события с цепочкой хешей. Исправления — только новыми событиями.
CREATE TABLE identity.events (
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

-- Ядро не может изменить постоянные сведения идентичности и не может изменить или удалить историю.
GRANT SELECT, INSERT ON TABLE identity.aurora TO aurora_app;
GRANT UPDATE (identity_version, key_version, head_seq, head_hash, version)
    ON TABLE identity.aurora TO aurora_app;
GRANT SELECT, INSERT ON TABLE identity.events TO aurora_app;

-- Экземпляр ядра — техническое представление идентичности (IDENTITY_V1.md §8).
-- У записей, созданных до PHASE-05, значение пустое.
ALTER TABLE system.instances
    ADD COLUMN aurora_id uuid REFERENCES identity.aurora (aurora_id);
