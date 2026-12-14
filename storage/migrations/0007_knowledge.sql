-- Знания и опыт Авроры (docs/03-identity-memory/KNOWLEDGE_V1.md §13, ADR-0031, ADR-0032).
-- История изменений подписана ключом Авроры; текущее состояние — в таблицах для поиска и сверяется с историей.
-- Содержание сущности, утверждения и записи опыта хранится только в строке: стирание удаляет его, не ломая подписей.

CREATE SCHEMA knowledge;
GRANT USAGE ON SCHEMA knowledge TO aurora_app;

-- Склейка массива ключей для поискового вектора: `array_to_string` не помечена неизменяемой, поэтому
-- выражение вычисляемого столбца с ней база не принимает. Функция только склеивает строки и неизменяема.
CREATE FUNCTION knowledge.array_text(text[]) RETURNS text
    LANGUAGE sql IMMUTABLE PARALLEL SAFE
    RETURN array_to_string($1, ' ');

-- История изменений знаний и опыта: подписанные события с цепочкой хешей.
CREATE TABLE knowledge.events (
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
CREATE TABLE knowledge.head (
    aurora_id uuid   PRIMARY KEY REFERENCES identity.aurora (aurora_id),
    head_seq  bigint NOT NULL
        CONSTRAINT head_head_seq_check CHECK (head_seq >= 1),
    head_hash bytea  NOT NULL
        CONSTRAINT head_head_hash_check CHECK (octet_length(head_hash) = 32),
    version   bigint NOT NULL DEFAULT 1
        CONSTRAINT head_version_check CHECK (version >= 1)
);

-- Сущности: понятия, люди, места, инструменты, проекты. Содержание стирается только владельцем.
CREATE TABLE knowledge.entities (
    entity_id    uuid        PRIMARY KEY,
    aurora_id    uuid        NOT NULL REFERENCES identity.aurora (aurora_id),
    created_seq  bigint      NOT NULL
        CONSTRAINT entities_created_seq_check CHECK (created_seq >= 1),
    created_at   timestamptz NOT NULL,
    status       text        NOT NULL
        CONSTRAINT entities_status_check CHECK (status IN ('active', 'archived', 'erased')),
    kind         text        NOT NULL
        CONSTRAINT entities_kind_check
        CHECK (kind IN ('concept', 'person', 'place', 'organization', 'tool', 'project', 'event', 'other')),
    name         text        NOT NULL
        CONSTRAINT entities_name_check CHECK (name ~ '^[a-z0-9-]{1,64}$'),
    source       text        NOT NULL
        CONSTRAINT entities_source_check
        CHECK (source IN ('owner', 'aurora', 'model', 'external', 'consolidation')),
    basis        text        NOT NULL
        CONSTRAINT entities_basis_check
        CHECK (basis IN ('confirmed', 'reported', 'inferred', 'hypothesis', 'generated')),
    confidence   smallint
        CONSTRAINT entities_confidence_check CHECK (confidence BETWEEN 0 AND 100),
    sensitivity  text        NOT NULL
        CONSTRAINT entities_sensitivity_check CHECK (sensitivity IN ('normal', 'personal')),
    content_hash bytea       NOT NULL
        CONSTRAINT entities_content_hash_check CHECK (octet_length(content_hash) = 32),
    -- Содержание (KNOWLEDGE_V1.md §2); у стёртой сущности — пусто.
    nonce        bytea
        CONSTRAINT entities_nonce_check CHECK (octet_length(nonce) = 16),
    title        text
        CONSTRAINT entities_title_check CHECK (char_length(title) BETWEEN 1 AND 200),
    description  text
        CONSTRAINT entities_description_check CHECK (char_length(description) <= 2000),
    domain       text
        CONSTRAINT entities_domain_check CHECK (domain ~ '^[a-z0-9-]{1,64}$'),
    aliases      text[]
        CONSTRAINT entities_aliases_check CHECK (cardinality(aliases) <= 10),
    source_ref   text
        CONSTRAINT entities_source_ref_check CHECK (char_length(source_ref) <= 500),
    search       tsvector GENERATED ALWAYS AS (
        to_tsvector('russian'::regconfig,
            coalesce(name, '') || ' ' || coalesce(title, '') || ' ' || coalesce(description, '') || ' '
            || coalesce(knowledge.array_text(aliases), ''))
    ) STORED,
    version      bigint      NOT NULL DEFAULT 1
        CONSTRAINT entities_version_check CHECK (version >= 1),
    CONSTRAINT entities_content_check CHECK (
        (status = 'erased' AND nonce IS NULL AND title IS NULL AND description IS NULL AND domain IS NULL
            AND aliases IS NULL AND source_ref IS NULL)
        OR (status <> 'erased' AND nonce IS NOT NULL AND title IS NOT NULL AND description IS NOT NULL
            AND domain IS NOT NULL AND aliases IS NOT NULL)
    )
);

-- Одно действующее имя на идентичность: архивная сущность имени не занимает (KNOWLEDGE_V1.md §2).
CREATE UNIQUE INDEX entities_active_name_key ON knowledge.entities (aurora_id, name)
    WHERE status = 'active';
CREATE INDEX entities_aurora_status_idx ON knowledge.entities (aurora_id, status);
CREATE INDEX entities_search_idx ON knowledge.entities USING gin (search);
CREATE INDEX entities_domain_idx ON knowledge.entities (aurora_id, domain) WHERE domain IS NOT NULL;

-- Утверждения о сущностях: субъект + свойство + значение или другая сущность.
CREATE TABLE knowledge.claims (
    claim_id     uuid        PRIMARY KEY,
    aurora_id    uuid        NOT NULL REFERENCES identity.aurora (aurora_id),
    created_seq  bigint      NOT NULL
        CONSTRAINT claims_created_seq_check CHECK (created_seq >= 1),
    created_at   timestamptz NOT NULL,
    status       text        NOT NULL
        CONSTRAINT claims_status_check
        CHECK (status IN ('active', 'superseded', 'archived', 'erased')),
    subject_id   uuid        NOT NULL REFERENCES knowledge.entities (entity_id),
    predicate    text        NOT NULL
        CONSTRAINT claims_predicate_check CHECK (predicate ~ '^[a-z0-9-]{1,64}$'),
    source       text        NOT NULL
        CONSTRAINT claims_source_check
        CHECK (source IN ('owner', 'aurora', 'model', 'external', 'consolidation')),
    basis        text        NOT NULL
        CONSTRAINT claims_basis_check
        CHECK (basis IN ('confirmed', 'reported', 'inferred', 'hypothesis', 'generated')),
    confidence   smallint
        CONSTRAINT claims_confidence_check CHECK (confidence BETWEEN 0 AND 100),
    sensitivity  text        NOT NULL
        CONSTRAINT claims_sensitivity_check CHECK (sensitivity IN ('normal', 'personal')),
    valid_from   timestamptz,
    valid_until  timestamptz,
    supersedes   uuid        REFERENCES knowledge.claims (claim_id),
    evidence     uuid[]      NOT NULL DEFAULT '{}',
    content_hash bytea       NOT NULL
        CONSTRAINT claims_content_hash_check CHECK (octet_length(content_hash) = 32),
    -- Содержание (KNOWLEDGE_V1.md §3); у стёртого утверждения текст удалён, структура остаётся.
    nonce        bytea
        CONSTRAINT claims_nonce_check CHECK (octet_length(nonce) = 16),
    object_id    uuid        REFERENCES knowledge.entities (entity_id),
    value        text
        CONSTRAINT claims_value_check CHECK (char_length(value) <= 500),
    statement    text
        CONSTRAINT claims_statement_check CHECK (char_length(statement) <= 500),
    source_ref   text
        CONSTRAINT claims_source_ref_check CHECK (char_length(source_ref) <= 500),
    dedup_hash   bytea
        CONSTRAINT claims_dedup_hash_check CHECK (octet_length(dedup_hash) = 32),
    search       tsvector GENERATED ALWAYS AS (
        to_tsvector('russian'::regconfig,
            coalesce(statement, '') || ' ' || coalesce(value, '') || ' ' || predicate)
    ) STORED,
    version      bigint      NOT NULL DEFAULT 1
        CONSTRAINT claims_version_check CHECK (version >= 1),
    CONSTRAINT claims_target_check CHECK (
        (status = 'erased' AND NOT (object_id IS NOT NULL AND value IS NOT NULL))
        OR (status <> 'erased' AND (object_id IS NULL) <> (value IS NULL))
    ),
    CONSTRAINT claims_valid_check CHECK (
        valid_until IS NULL OR (valid_from IS NOT NULL AND valid_until >= valid_from)
    ),
    CONSTRAINT claims_supersedes_check CHECK (supersedes IS NULL OR supersedes <> claim_id),
    CONSTRAINT claims_evidence_check CHECK (cardinality(evidence) <= 20),
    CONSTRAINT claims_content_check CHECK (
        (status = 'erased' AND nonce IS NULL AND value IS NULL AND statement IS NULL AND source_ref IS NULL
            AND dedup_hash IS NULL)
        OR (status <> 'erased' AND nonce IS NOT NULL AND dedup_hash IS NOT NULL)
    )
);

-- Одно действующее утверждение на ключ (субъект, свойство, значение или объект).
CREATE UNIQUE INDEX claims_active_dedup_key ON knowledge.claims (aurora_id, dedup_hash)
    WHERE status = 'active';
CREATE INDEX claims_aurora_status_idx ON knowledge.claims (aurora_id, status);
CREATE INDEX claims_subject_idx ON knowledge.claims (aurora_id, subject_id, predicate);
CREATE INDEX claims_search_idx ON knowledge.claims USING gin (search);

-- Связи между сущностями. В версии 1 не удаляются и не изменяются.
CREATE TABLE knowledge.relations (
    relation_id   uuid        PRIMARY KEY,
    aurora_id     uuid        NOT NULL REFERENCES identity.aurora (aurora_id),
    created_seq   bigint      NOT NULL
        CONSTRAINT relations_created_seq_check CHECK (created_seq >= 1),
    created_at    timestamptz NOT NULL,
    from_id       uuid        NOT NULL REFERENCES knowledge.entities (entity_id),
    to_id         uuid        NOT NULL REFERENCES knowledge.entities (entity_id),
    relation_type text        NOT NULL
        CONSTRAINT relations_type_check
        CHECK (relation_type IN ('related-to', 'part-of', 'kind-of', 'uses', 'produces', 'causes',
            'supports', 'contradicts', 'derived-from')),
    source        text        NOT NULL
        CONSTRAINT relations_source_check
        CHECK (source IN ('owner', 'aurora', 'model', 'external', 'consolidation')),
    basis         text        NOT NULL
        CONSTRAINT relations_basis_check
        CHECK (basis IN ('confirmed', 'reported', 'inferred', 'hypothesis', 'generated')),
    confidence    smallint
        CONSTRAINT relations_confidence_check CHECK (confidence BETWEEN 0 AND 100),
    evidence      uuid[]      NOT NULL DEFAULT '{}',
    CONSTRAINT relations_self_check CHECK (from_id <> to_id),
    CONSTRAINT relations_unique_key UNIQUE (from_id, to_id, relation_type),
    CONSTRAINT relations_evidence_check CHECK (cardinality(evidence) <= 20)
);

CREATE INDEX relations_to_idx ON knowledge.relations (to_id);

-- Опыт: ситуация, действие, исход, вывод и применимость (KNOWLEDGE_V1.md §8).
CREATE TABLE knowledge.experiences (
    experience_id uuid        PRIMARY KEY,
    aurora_id     uuid        NOT NULL REFERENCES identity.aurora (aurora_id),
    created_seq   bigint      NOT NULL
        CONSTRAINT experiences_created_seq_check CHECK (created_seq >= 1),
    created_at    timestamptz NOT NULL,
    status        text        NOT NULL
        CONSTRAINT experiences_status_check CHECK (status IN ('active', 'archived', 'erased')),
    outcome       text        NOT NULL
        CONSTRAINT experiences_outcome_check CHECK (outcome IN ('success', 'failure', 'partial')),
    source        text        NOT NULL
        CONSTRAINT experiences_source_check
        CHECK (source IN ('owner', 'aurora', 'model', 'external', 'consolidation')),
    basis         text        NOT NULL
        CONSTRAINT experiences_basis_check
        CHECK (basis IN ('confirmed', 'reported', 'inferred', 'hypothesis', 'generated')),
    confidence    smallint
        CONSTRAINT experiences_confidence_check CHECK (confidence BETWEEN 0 AND 100),
    sensitivity   text        NOT NULL
        CONSTRAINT experiences_sensitivity_check CHECK (sensitivity IN ('normal', 'personal')),
    memory_refs   uuid[]      NOT NULL DEFAULT '{}',
    content_hash  bytea       NOT NULL
        CONSTRAINT experiences_content_hash_check CHECK (octet_length(content_hash) = 32),
    -- Содержание; у стёртой записи — пусто.
    nonce         bytea
        CONSTRAINT experiences_nonce_check CHECK (octet_length(nonce) = 16),
    situation     text
        CONSTRAINT experiences_situation_check CHECK (char_length(situation) BETWEEN 1 AND 2000),
    action        text
        CONSTRAINT experiences_action_check CHECK (char_length(action) BETWEEN 1 AND 2000),
    lesson        text
        CONSTRAINT experiences_lesson_check CHECK (char_length(lesson) <= 2000),
    applies_to    text[]
        CONSTRAINT experiences_applies_to_check CHECK (cardinality(applies_to) <= 20),
    domain        text
        CONSTRAINT experiences_domain_check CHECK (domain ~ '^[a-z0-9-]{1,64}$'),
    search        tsvector GENERATED ALWAYS AS (
        to_tsvector('russian'::regconfig,
            coalesce(situation, '') || ' ' || coalesce(action, '') || ' ' || coalesce(lesson, '') || ' '
            || coalesce(knowledge.array_text(applies_to), ''))
    ) STORED,
    version       bigint      NOT NULL DEFAULT 1
        CONSTRAINT experiences_version_check CHECK (version >= 1),
    CONSTRAINT experiences_memory_refs_check CHECK (cardinality(memory_refs) <= 20),
    CONSTRAINT experiences_content_check CHECK (
        (status = 'erased' AND nonce IS NULL AND situation IS NULL AND action IS NULL AND lesson IS NULL
            AND applies_to IS NULL AND domain IS NULL)
        OR (status <> 'erased' AND nonce IS NOT NULL AND situation IS NOT NULL AND action IS NOT NULL
            AND lesson IS NOT NULL AND applies_to IS NOT NULL)
    )
);

CREATE INDEX experiences_aurora_status_idx ON knowledge.experiences (aurora_id, status);
CREATE INDEX experiences_search_idx ON knowledge.experiences USING gin (search);
CREATE INDEX experiences_applies_to_idx ON knowledge.experiences USING gin (applies_to);

-- Ядро дополняет историю и связи, добавляет записи и меняет только их состояние и содержание (стирание).
-- Удалить строки или переписать историю не может; подмена строк обнаруживается проверкой.
GRANT SELECT, INSERT ON TABLE knowledge.events TO aurora_app;
GRANT SELECT, INSERT ON TABLE knowledge.head TO aurora_app;
GRANT UPDATE (head_seq, head_hash, version) ON TABLE knowledge.head TO aurora_app;
GRANT SELECT, INSERT ON TABLE knowledge.entities TO aurora_app;
GRANT UPDATE (status, nonce, title, description, domain, aliases, source_ref, version)
    ON TABLE knowledge.entities TO aurora_app;
GRANT SELECT, INSERT ON TABLE knowledge.claims TO aurora_app;
GRANT UPDATE (status, nonce, object_id, value, statement, source_ref, dedup_hash, version)
    ON TABLE knowledge.claims TO aurora_app;
GRANT SELECT, INSERT ON TABLE knowledge.relations TO aurora_app;
GRANT SELECT, INSERT ON TABLE knowledge.experiences TO aurora_app;
GRANT UPDATE (status, nonce, situation, action, lesson, applies_to, domain, version)
    ON TABLE knowledge.experiences TO aurora_app;
