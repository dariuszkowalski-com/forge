use anyhow::Result;
use forge_domain::{Model, ProviderId, ProviderModels};

use crate::dto::openai::Error as OpenAIError;

/// Models collected from every configured provider, together with the providers
/// whose models could not be loaded.
#[derive(Debug, Default)]
pub struct AllProviderModels {
    /// Models of the providers that answered.
    pub models: Vec<ProviderModels>,
    /// Providers that failed, with the reason of each failure.
    pub failures: Vec<(ProviderId, anyhow::Error)>,
}

impl AllProviderModels {
    /// Splits per-provider results into loaded models and failures, so that one
    /// failing provider does not hide the models of the others.
    ///
    /// # Errors
    /// Returns the first failure when providers were queried and none of them
    /// succeeded.
    pub(crate) fn from_results(
        results: impl IntoIterator<Item = (ProviderId, Result<Vec<Model>>)>,
    ) -> Result<Self> {
        let mut all = Self::default();
        for (provider_id, result) in results {
            match result {
                Ok(models) => all.models.push(ProviderModels { provider_id, models }),
                Err(error) => {
                    tracing::warn!(provider_id = %provider_id, error = ?error, "Failed to load provider models");
                    all.failures.push((provider_id, error));
                }
            }
        }

        if all.models.is_empty() && !all.failures.is_empty() {
            let (provider_id, error) = all.failures.swap_remove(0);
            return Err(error.context(format!("Failed to load models from {provider_id}")));
        }

        Ok(all)
    }
}

/// Describes a provider failure in one short line: the outermost message and,
/// when recognized, the kind of cause. Other causes are left out on purpose:
/// for HTTP errors they contain the raw response body, which can be long and
/// may echo the rejected API key.
pub fn summarize_provider_failure(error: &anyhow::Error) -> String {
    let cause = error.chain().find_map(|cause| {
        if let Some(OpenAIError::InvalidStatusCode(status)) = cause.downcast_ref() {
            Some(format!("HTTP {status}"))
        } else if cause.is::<serde_json::Error>() {
            Some("unexpected response format".to_string())
        } else {
            cause
                .downcast_ref::<std::io::Error>()
                .map(|error| error.kind().to_string())
        }
    });

    match cause {
        Some(cause) => format!("{error} ({cause})"),
        None => error.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    fn failure(message: &str) -> Result<Vec<Model>> {
        Err(anyhow::anyhow!(message.to_string()))
    }

    type Summary = (Vec<(ProviderId, usize)>, Vec<(ProviderId, String)>);

    fn summary(all: &AllProviderModels) -> Summary {
        (
            all.models
                .iter()
                .map(|pm| (pm.provider_id.clone(), pm.models.len()))
                .collect(),
            all.failures
                .iter()
                .map(|(id, error)| (id.clone(), error.to_string()))
                .collect(),
        )
    }

    #[test]
    fn test_failing_provider_does_not_hide_the_others() {
        let fixture = vec![
            (ProviderId::OPENAI_COMPATIBLE, failure("401")),
            (ProviderId::ANTHROPIC, Ok(vec![Model::new("qwen")])),
            (ProviderId::XAI, failure("bad json")),
        ];

        let actual = summary(&AllProviderModels::from_results(fixture).unwrap());

        let expected = (
            vec![(ProviderId::ANTHROPIC, 1)],
            vec![
                (ProviderId::OPENAI_COMPATIBLE, "401".to_string()),
                (ProviderId::XAI, "bad json".to_string()),
            ],
        );
        assert_eq!(actual, expected);
    }

    #[test]
    fn test_all_providers_failing_returns_first_error_with_provider() {
        let fixture = vec![
            (ProviderId::OPENAI_COMPATIBLE, failure("401")),
            (ProviderId::XAI, failure("bad json")),
        ];

        let actual = format!(
            "{:#}",
            AllProviderModels::from_results(fixture).unwrap_err()
        );

        let expected = "Failed to load models from OpenAICompatible: 401";
        assert_eq!(actual, expected);
    }

    #[test]
    fn test_empty_model_list_counts_as_success() {
        let fixture = vec![
            (ProviderId::ANTHROPIC, Ok(vec![])),
            (ProviderId::XAI, failure("bad json")),
        ];

        let actual = summary(&AllProviderModels::from_results(fixture).unwrap());

        let expected = (
            vec![(ProviderId::ANTHROPIC, 0)],
            vec![(ProviderId::XAI, "bad json".to_string())],
        );
        assert_eq!(actual, expected);
    }

    #[test]
    fn test_failure_summary_shows_status_without_response_body() {
        let fixture = anyhow::Error::from(OpenAIError::InvalidStatusCode(401))
            .context("Received API Key = sk-secret")
            .context("401 GET http://localhost/v1/models")
            .context("Failed to fetch the models");

        let actual = summarize_provider_failure(&fixture);

        let expected = "Failed to fetch the models (HTTP 401)";
        assert_eq!(actual, expected);
    }

    #[test]
    fn test_failure_summary_hides_unrecognized_cause() {
        let fixture = anyhow::anyhow!("Received API Key = sk-secret").context("Failed to fetch");

        let actual = summarize_provider_failure(&fixture);

        let expected = "Failed to fetch";
        assert_eq!(actual, expected);
    }

    #[test]
    fn test_failure_summary_shows_kind_of_connection_error() {
        let fixture = anyhow::Error::from(std::io::Error::new(
            std::io::ErrorKind::ConnectionRefused,
            "http://sk-secret.localhost",
        ))
        .context("Failed to fetch the models");

        let actual = summarize_provider_failure(&fixture);

        let expected = "Failed to fetch the models (connection refused)";
        assert_eq!(actual, expected);
    }

    #[test]
    fn test_failure_summary_reports_unreadable_response() {
        let fixture = anyhow::Error::from(serde_json::from_str::<u8>("[]").unwrap_err())
            .context("Failed to deserialize models response");

        let actual = summarize_provider_failure(&fixture);

        let expected = "Failed to deserialize models response (unexpected response format)";
        assert_eq!(actual, expected);
    }

    #[test]
    fn test_failure_summary_keeps_error_without_context() {
        let fixture = anyhow::anyhow!("Provider models configuration is required");

        let actual = summarize_provider_failure(&fixture);

        let expected = "Provider models configuration is required";
        assert_eq!(actual, expected);
    }

    #[test]
    fn test_no_configured_providers_is_not_an_error() {
        let actual = summary(&AllProviderModels::from_results(vec![]).unwrap());

        let expected = (vec![], vec![]);
        assert_eq!(actual, expected);
    }
}
