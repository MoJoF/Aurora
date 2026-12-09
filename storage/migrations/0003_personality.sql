-- Личность Авроры (docs/03-identity-memory/PERSONALITY_V1.md §8, ADR-0018).
-- Профиль не хранится отдельно: он собирается из истории изменений.

CREATE SCHEMA personality;
GRANT USAGE ON SCHEMA personality TO aurora_app;

-- История изменений личности: подписанные события с цепочкой хешей. Исправления — только новыми событиями.
CREATE TABLE personality.events (
    aurora_id   uuid        NOT NULL REFERENCES identity.aurora (aurora_id),
    seq         bigint      NOT NULL
        CONSTRAINT events_seq_check CHECK (seq >= 1),
    event_id    uuid        NOT NULL
        CONSTRAINT events_event_id_key UNIQUE,
    event_type  text        NOT NULL
        CONSTRAINT events_event_type_check CHECK (event_type ~ '^[a-z]+(\.[a-z_]+)+$'),
    recorded_at timestamptz NOT NULL,
    payload     bytea       NOT NULL
        CONSTRAINT events_payload_check CHECK (octet_length(payload) BETWEEN 1 AND 65536),
    hash        bytea       NOT NULL
        CONSTRAINT events_hash_check CHECK (octet_length(hash) = 32)
        CONSTRAINT events_hash_key UNIQUE,
    signature   bytea       NOT NULL
        CONSTRAINT events_signature_check CHECK (octet_length(signature) = 64),
    PRIMARY KEY (aurora_id, seq)
);

-- Последнее событие истории: одна строка на идентичность.
CREATE TABLE personality.head (
    aurora_id uuid   PRIMARY KEY REFERENCES identity.aurora (aurora_id),
    head_seq  bigint NOT NULL
        CONSTRAINT head_head_seq_check CHECK (head_seq >= 1),
    head_hash bytea  NOT NULL
        CONSTRAINT head_head_hash_check CHECK (octet_length(head_hash) = 32),
    version   bigint NOT NULL DEFAULT 1
        CONSTRAINT head_version_check CHECK (version >= 1)
);

-- Ядро может только дополнять историю и переносить её вершину; изменить или удалить историю не может.
GRANT SELECT, INSERT ON TABLE personality.events TO aurora_app;
GRANT SELECT, INSERT ON TABLE personality.head TO aurora_app;
GRANT UPDATE (head_seq, head_hash, version) ON TABLE personality.head TO aurora_app;
