//! Оценка ответа, версия 1 (`AI_GATEWAY_V1.md` §7): структурные признаки для журнала обращений.
//! Смысловая оценка качества — TBD.

use crate::provider::{FinishReason, ModelResponse};

/// Признак ответа.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Flag {
    /// Пустой ответ.
    Empty,
    /// Ответ обрезан пределом длины.
    Length,
    /// Ответ остановлен фильтром поставщика.
    ContentFilter,
    /// Ответила не та модель, которую запросили.
    ModelMismatch,
}

impl Flag {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Empty => "empty",
            Self::Length => "length",
            Self::ContentFilter => "content_filter",
            Self::ModelMismatch => "model_mismatch",
        }
    }
}

/// Признаки ответа; `requested_model` — имя модели у поставщика из реестра.
#[must_use]
pub fn flags(requested_model: &str, response: &ModelResponse) -> Vec<Flag> {
    let mut flags = Vec::new();
    if response.text.trim().is_empty() {
        flags.push(Flag::Empty);
    }
    match response.finish {
        FinishReason::Length => flags.push(Flag::Length),
        FinishReason::ContentFilter => flags.push(Flag::ContentFilter),
        FinishReason::Stop | FinishReason::Other => {}
    }
    if !response
        .provider_model
        .eq_ignore_ascii_case(requested_model)
    {
        flags.push(Flag::ModelMismatch);
    }
    flags
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::provider::Usage;

    fn response(text: &str, finish: FinishReason, model: &str) -> ModelResponse {
        ModelResponse {
            text: text.into(),
            finish,
            provider_model: model.into(),
            usage: Usage::default(),
        }
    }

    #[test]
    fn normal_answer_has_no_flags() {
        assert!(
            flags(
                "deepseek-flash",
                &response("ок", FinishReason::Stop, "deepseek-flash")
            )
            .is_empty()
        );
    }

    #[test]
    fn structural_problems_are_flagged() {
        assert_eq!(
            flags(
                "deepseek-flash",
                &response("обрезано", FinishReason::Length, "deepseek-flash")
            ),
            [Flag::Length]
        );
        assert_eq!(
            flags(
                "deepseek-flash",
                &response(" ", FinishReason::ContentFilter, "other-model")
            ),
            [Flag::Empty, Flag::ContentFilter, Flag::ModelMismatch]
        );
    }
}
