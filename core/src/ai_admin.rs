//! Команды владельца `aurora ai …` (`AI_GATEWAY_V1.md` §9).
//!
//! Выполняются в контейнере ядра с ролью базы ядра и ключом модели из секрета, как `aurora memory …`.
//! Результат — JSON в stdout, ошибка — текст в stderr и код выхода. Разговор не сохраняется: каждое
//! `ask` — отдельное обращение. Состояние моделей (Circuit Breaker) живёт в процессе: у команды оно своё.

use std::path::Path;

use aurora_ai::health::Refusal;
use aurora_ai::journal::Initiator;
use aurora_ai::{Attempt, Gateway, ModelSpec, SkipReason, Skipped};
use aurora_memory::time::{format_utc, parse_utc};
use aurora_storage::intelligence::UsageRow;
use aurora_storage::{Database, Uuid};
use serde_json::{Value, json};

use crate::ai::{self, Answer, Ask, AskError, MAX_MESSAGE_CHARS};
use crate::identity_admin::{
    CliError, connect_with, identity_failure, load_config, storage_failure,
};
use crate::memory_admin::memory_failure;
use crate::personality_admin::{personality_failure, read_input};
use crate::{CoreConfig, secret};

/// Справка по командам.
pub const USAGE: &str = "\
использование: aurora ai <команда>
  ask [--show-context] [--model <id>] <сообщение…|->
                                     спросить Аврору (`-` — сообщение из stdin); --show-context — показать
                                     текст, отправленный модели; --model — только эта модель, без резервных
  models                             реестр моделей: порядок, цены, разрешение personal, ключ
  usage [--from <дата>] [--to <дата>] обращения и расходы по дням и моделям (--to — включительно)
даты: ГГГГ-ММ-ДД или ГГГГ-ММ-ДДTЧЧ:ММ:ССZ (UTC)";

const DAY_MS: i64 = 86_400_000;

/// Команда.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    Ask {
        /// Сообщение; `None` — из stdin.
        message: Option<String>,
        model: Option<String>,
        show_context: bool,
    },
    Models,
    Usage {
        from_ms: Option<i64>,
        /// Конец периода, не включая.
        to_ms: Option<i64>,
    },
}

fn usage(message: &str) -> CliError {
    CliError::Usage(format!("{message}\n{USAGE}"))
}

fn parse_ask(args: &[String]) -> Result<Command, CliError> {
    let mut model = None;
    let mut show_context = false;
    let mut words: Vec<&str> = Vec::new();
    let mut rest = args.iter();
    while let Some(arg) = rest.next() {
        match arg.as_str() {
            "--show-context" => show_context = true,
            "--model" => {
                model = Some(
                    rest.next()
                        .cloned()
                        .ok_or_else(|| usage("--model: нужен идентификатор модели"))?,
                );
            }
            // Всё после `--` — текст сообщения, даже если похоже на флаг.
            "--" => {
                words.extend(rest.by_ref().map(String::as_str));
            }
            flag if flag.starts_with("--") => {
                return Err(usage(&format!("{flag}: неизвестный флаг")));
            }
            word => words.push(word),
        }
    }
    let message = match words.as_slice() {
        [] => return Err(usage("ask: нужно сообщение")),
        ["-"] => None,
        _ => Some(words.join(" ")),
    };
    Ok(Command::Ask {
        message,
        model,
        show_context,
    })
}

fn date(text: &str, flag: &str, end: bool) -> Result<i64, CliError> {
    let ms = parse_utc(text).map_err(|e| usage(&format!("{flag}: {e}")))?;
    // `--to 2026-12-09` — весь этот день включительно.
    Ok(if end && text.len() == 10 {
        ms + DAY_MS
    } else {
        ms
    })
}

/// Разбирает аргументы после `ai`.
///
/// # Errors
/// [`CliError::Usage`].
pub fn parse(args: &[String]) -> Result<Command, CliError> {
    match args {
        [cmd, rest @ ..] if cmd == "ask" => parse_ask(rest),
        [cmd] if cmd == "models" => Ok(Command::Models),
        [cmd, rest @ ..] if cmd == "usage" => {
            let (mut from_ms, mut to_ms) = (None, None);
            let mut rest = rest.iter();
            while let Some(flag) = rest.next() {
                let value = rest
                    .next()
                    .ok_or_else(|| usage(&format!("{flag}: нужно значение")))?;
                match flag.as_str() {
                    "--from" => from_ms = Some(date(value, flag, false)?),
                    "--to" => to_ms = Some(date(value, flag, true)?),
                    _ => return Err(usage(&format!("{flag}: неизвестный флаг"))),
                }
            }
            if let (Some(from), Some(to)) = (from_ms, to_ms)
                && from >= to
            {
                return Err(usage("--from должно быть раньше --to"));
            }
            Ok(Command::Usage { from_ms, to_ms })
        }
        [] => Err(usage("не указана команда")),
        _ => Err(usage("неизвестная команда или аргументы")),
    }
}

/// Миллионные доли → десятичная строка (`1506` → `"0.001506"`).
#[must_use]
pub fn amount(micro: u64) -> String {
    format!("{}.{:06}", micro / 1_000_000, micro % 1_000_000)
}

fn amount_signed(micro: i64) -> String {
    amount(u64::try_from(micro).unwrap_or(0))
}

/// Цена без лишних нулей (`300000` → `"0.3"`).
fn price(micro: u64) -> String {
    let text = amount(micro);
    text.trim_end_matches('0').trim_end_matches('.').to_owned()
}

fn describe_attempt(attempt: &Attempt) -> Value {
    json!({
        "model": attempt.model_id,
        "number": attempt.number,
        "error": attempt.error.map(|c| c.as_str()),
        "duration_ms": u64::try_from(attempt.duration.as_millis()).unwrap_or(u64::MAX),
    })
}

fn describe_skip(skip: &Skipped) -> Value {
    let reason = match skip.reason {
        SkipReason::Unavailable(Refusal::CoolingDown { retry_in }) => {
            format!("отключена после сбоев, ещё {} с", retry_in.as_secs().max(1))
        }
        SkipReason::Unavailable(Refusal::ProbeInFlight) => "идёт пробная попытка".to_owned(),
        SkipReason::Unavailable(Refusal::Disabled { cause }) => {
            format!("отключена до перезапуска ({})", cause.as_str())
        }
        SkipReason::PersonalNotAllowed => "личные данные этой модели не разрешены".to_owned(),
        SkipReason::ContextTooSmall { estimated_tokens } => {
            format!("запрос не помещается в контекст (~{estimated_tokens} токенов)")
        }
    };
    json!({ "model": skip.model_id, "reason": reason })
}

fn describe_answer(answer: &Answer, show_context: bool) -> Value {
    let done = &answer.completion;
    let usage = done.usage();
    let mut out = json!({
        "request_id": answer.request_id,
        "answer": done.response.text,
        "model": done.model_id,
        "provider_model": done.response.provider_model,
        "finish": done.response.finish.as_str(),
        "flags": answer.flags.iter().map(|f| f.as_str()).collect::<Vec<_>>(),
        "tokens": {
            "input_cached": usage.input_cached,
            "input_uncached": usage.input_uncached,
            "output": usage.output,
            "reasoning": usage.reasoning,
        },
        "cost": {
            "amount": amount(answer.cost_micro),
            "currency": done.model.prices.currency,
            "basis": "оценка по ценам реестра (пиковый тариф); списание поставщика может быть меньше",
        },
        "memories": {
            "found": answer.memories_found,
            "excluded_personal": done.sent.excluded_personal,
            "includes_personal": done.sent.includes_personal,
        },
        "attempts": done.attempts.iter().map(describe_attempt).collect::<Vec<_>>(),
        "skipped": done.skipped.iter().map(describe_skip).collect::<Vec<_>>(),
    });
    if show_context {
        out["context"] = done
            .sent
            .request
            .messages
            .iter()
            .map(|m| json!({ "role": m.role.as_str(), "content": m.content }))
            .collect();
    }
    out
}

fn describe_model(
    position: usize,
    spec: &ModelSpec,
    env: &dyn Fn(&str) -> Option<String>,
) -> Value {
    // Ключ читается только для проверки наличия и прав файла; значение не выводится и сразу удаляется.
    let key = match &spec.api_key_secret {
        None => "не требуется".to_owned(),
        Some(name) => match secret::load(name, env) {
            Ok(_) => format!("{name}: загружен"),
            Err(e) => format!("нет: {e}"),
        },
    };
    json!({
        "order": position + 1,
        "role": if position == 0 { "основная" } else { "резервная" },
        "id": spec.id,
        "provider": spec.provider.as_str(),
        "model": spec.model,
        "base_url": spec.base_url,
        "local": spec.local,
        "context_tokens": spec.context_tokens,
        "max_output_tokens": spec.max_output_tokens,
        "temperature": spec.temperature,
        "thinking": spec.thinking,
        "allow_personal": spec.allow_personal,
        "prices_per_mtok": {
            "currency": spec.prices.currency,
            "input": price(spec.prices.input_micro_per_mtok),
            "input_cached": price(spec.prices.input_cached_micro_per_mtok),
            "output": price(spec.prices.output_micro_per_mtok),
        },
        "key": key,
    })
}

fn describe_usage(rows: &[UsageRow]) -> Value {
    let mut totals: std::collections::BTreeMap<String, (i64, i64, i64)> =
        std::collections::BTreeMap::new();
    let mut failed_without_model = 0;
    for row in rows {
        match &row.currency {
            Some(currency) => {
                let total = totals.entry(currency.clone()).or_default();
                total.0 += row.requests;
                total.1 += row.failed;
                total.2 += row.cost_micro;
            }
            None => failed_without_model += row.failed,
        }
    }
    json!({
        "days": rows.iter().map(|r| json!({
            "day": r.day,
            "model": r.model_id,
            "requests": r.requests,
            "failed": r.failed,
            "tokens": {
                "input_cached": r.input_cached_tokens,
                "input_uncached": r.input_uncached_tokens,
                "output": r.output_tokens,
                "reasoning": r.reasoning_tokens,
            },
            "cost": r.currency.as_ref().map(|c| json!({ "amount": amount_signed(r.cost_micro), "currency": c })),
        })).collect::<Vec<_>>(),
        "totals": totals.iter().map(|(currency, (requests, failed, cost))| json!({
            "currency": currency,
            "requests": requests,
            "failed": failed,
            "cost": amount_signed(*cost),
        })).collect::<Vec<_>>(),
        "failed_without_answer": failed_without_model,
        "note": "стоимость — оценка по ценам реестра; неудачные обращения записаны с нулевой стоимостью",
    })
}

fn ask_failure(error: AskError) -> CliError {
    match error {
        AskError::Input(text) => CliError::Refused(text),
        AskError::Personality(e) => personality_failure(e),
        AskError::Memory(e) => memory_failure(e),
        e @ AskError::Model { .. } => CliError::Refused(e.to_string()),
        AskError::Journal { error, .. } => CliError::Other(format!(
            "журнал обращений не записан, ответ не выдан: {}",
            storage_failure(&error)
        )),
    }
}

/// Шлюз по конфигурации; выключенный слой — ошибка конфигурации.
fn gateway(config: &CoreConfig, env: &dyn Fn(&str) -> Option<String>) -> Result<Gateway, CliError> {
    ai::connect(&config.ai, env)
        .map_err(|e| CliError::Config(e.to_string()))?
        .ok_or_else(|| {
            CliError::Config(
                "интеллектуальный слой выключен: [ai] enabled = false в конфигурации окружения"
                    .into(),
            )
        })
}

/// Выполняет команду. `env` — источник переменных окружения.
///
/// # Errors
/// [`CliError`] с кодом выхода.
pub async fn execute(
    command: Command,
    env: &dyn Fn(&str) -> Option<String>,
) -> Result<Value, CliError> {
    let config = load_config(env)?;
    match command {
        Command::Models => {
            let registry = config
                .ai
                .validate()
                .map_err(|e| CliError::Config(e.to_string()))?;
            Ok(json!({
                "enabled": registry.enabled,
                "max_attempts": registry.retry.max_attempts,
                "timeout_secs": registry.timeout.as_secs(),
                "models": registry.models.iter().enumerate()
                    .map(|(i, spec)| describe_model(i, spec, env))
                    .collect::<Vec<_>>(),
            }))
        }
        Command::Ask {
            message,
            model,
            show_context,
        } => {
            // Секреты и ввод — до подключения к базе: их ошибки не зависят от доступности базы.
            let gateway = gateway(&config, env)?;
            if let Some(id) = &model
                && !gateway.models().iter().any(|(spec, _)| &spec.id == id)
            {
                return Err(usage(&format!("--model: модели {id:?} нет в реестре")));
            }
            let message = match message {
                Some(text) => text,
                None => read_input(Path::new("-"), "сообщение")?,
            };
            if message.chars().count() > MAX_MESSAGE_CHARS {
                return Err(CliError::Refused(format!(
                    "сообщение длиннее {MAX_MESSAGE_CHARS} символов"
                )));
            }
            let request = Ask {
                message,
                history: Vec::new(),
                model,
                initiator: Initiator::Owner,
                correlation_id: Uuid::now_v7(),
            };
            let db = connect_with(&config, env).await?;
            let result = ai::ask(&db, &gateway, &request).await;
            db.close().await;
            result
                .map(|answer| describe_answer(&answer, show_context))
                .map_err(ask_failure)
        }
        Command::Usage { from_ms, to_ms } => {
            let db = connect_with(&config, env).await?;
            let result = usage_report(&db, from_ms, to_ms).await;
            db.close().await;
            let rows = result?;
            let mut out = describe_usage(&rows);
            out["from"] = json!(from_ms.map(format_utc));
            out["to_exclusive"] = json!(to_ms.map(format_utc));
            Ok(out)
        }
    }
}

async fn usage_report(
    db: &Database,
    from_ms: Option<i64>,
    to_ms: Option<i64>,
) -> Result<Vec<UsageRow>, CliError> {
    let identity = aurora_identity::load(db)
        .await
        .map_err(identity_failure)?
        .ok_or_else(|| identity_failure(aurora_identity::IdentityError::NotCreated))?;
    let mut tx = db.begin().await.map_err(|e| storage_failure(&e))?;
    let rows = tx
        .intelligence()
        .usage(identity.aurora_id, from_ms, to_ms)
        .await
        .map_err(|e| storage_failure(&e))?;
    tx.rollback().await.map_err(|e| storage_failure(&e))?;
    Ok(rows)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn commands_are_parsed() {
        assert_eq!(
            parse(&args(&["ask", "Как", "дела?"])).unwrap(),
            Command::Ask {
                message: Some("Как дела?".into()),
                model: None,
                show_context: false,
            }
        );
        assert_eq!(
            parse(&args(&[
                "ask",
                "--show-context",
                "--model",
                "local",
                "Привет",
                "--",
                "--не флаг"
            ]))
            .unwrap(),
            Command::Ask {
                message: Some("Привет --не флаг".into()),
                model: Some("local".into()),
                show_context: true,
            }
        );
        assert_eq!(
            parse(&args(&["ask", "-"])).unwrap(),
            Command::Ask {
                message: None,
                model: None,
                show_context: false,
            }
        );
        assert_eq!(parse(&args(&["models"])).unwrap(), Command::Models);
        let day = parse_utc("2026-12-09").unwrap();
        assert_eq!(
            parse(&args(&[
                "usage",
                "--from",
                "2026-12-09",
                "--to",
                "2026-12-09"
            ]))
            .unwrap(),
            Command::Usage {
                from_ms: Some(day),
                to_ms: Some(day + DAY_MS),
            }
        );
        assert_eq!(
            parse(&args(&["usage"])).unwrap(),
            Command::Usage {
                from_ms: None,
                to_ms: None
            }
        );
        for bad in [
            &[][..],
            &["ask"][..],
            &["ask", "--show-context"][..],
            &["ask", "привет", "--model"][..],
            &["ask", "--verbose", "привет"][..],
            &["models", "all"][..],
            &["usage", "--from"][..],
            &["usage", "--from", "вчера"][..],
            &["usage", "--from", "2026-12-10", "--to", "2026-12-09"][..],
            &["usage", "--day", "2026-12-09"][..],
            &["chat"][..],
        ] {
            let error = parse(&args(bad)).unwrap_err();
            assert_eq!(error.exit_code(), 2, "{bad:?}");
        }
    }

    #[test]
    fn amounts_have_no_floating_point() {
        assert_eq!(amount(1_506), "0.001506");
        assert_eq!(amount(1_506_000), "1.506000");
        assert_eq!(price(300_000), "0.3");
        assert_eq!(price(6_000), "0.006");
        assert_eq!(price(2_000_000), "2");
        assert_eq!(price(0), "0");
        assert_eq!(amount_signed(-1), "0.000000");
    }

    #[test]
    fn usage_totals_by_currency() {
        let row = |model: Option<&str>, currency: Option<&str>, requests, failed, cost| UsageRow {
            day: "2026-12-09".into(),
            model_id: model.map(Into::into),
            currency: currency.map(Into::into),
            requests,
            failed,
            input_cached_tokens: 0,
            input_uncached_tokens: 0,
            output_tokens: 0,
            reasoning_tokens: 0,
            cost_micro: cost,
        };
        let out = describe_usage(&[
            row(None, None, 2, 2, 0),
            row(Some("a"), Some("USD"), 3, 0, 1_000),
            row(Some("b"), Some("USD"), 1, 0, 506),
        ]);
        assert_eq!(out["totals"][0]["cost"], "0.001506");
        assert_eq!(out["totals"][0]["requests"], 4);
        assert_eq!(out["failed_without_answer"], 2);
        assert_eq!(out["days"].as_array().unwrap().len(), 3);
    }

    #[test]
    fn disabled_layer_is_a_configuration_error() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join(crate::config::DEFAULT_CONFIG_DIR)
            .display()
            .to_string();
        // Окружение test: слой выключен — `ask` отказывает с кодом 78 до обращения к базе.
        let env = move |name: &str| match name {
            "AURORA_ENV" => Some("test".to_owned()),
            "AURORA_CONFIG_DIR" => Some(dir.clone()),
            _ => None,
        };
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        let ask = Command::Ask {
            message: Some("привет".into()),
            model: None,
            show_context: false,
        };
        let error = runtime.block_on(execute(ask, &env)).unwrap_err();
        assert_eq!(error.exit_code(), 78, "{error}");
        let models = runtime.block_on(execute(Command::Models, &env)).unwrap();
        assert_eq!(models["enabled"], false);
    }
}
