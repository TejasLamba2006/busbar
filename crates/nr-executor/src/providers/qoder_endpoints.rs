/// Qoder deployments never route to each other (Go `QoderRegion`).
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum Region {
    Intl,
    Cn,
}

/// Go `QoderChatSigPath`: the COSY-signed inference path, relative to `/algo`.
pub(crate) const CHAT_SIG_PATH: &str = "/api/v2/service/pro/sse/agent_chat_generation";
/// Go `QoderImageUploadSigPath`.
pub(crate) const IMAGE_UPLOAD_SIG_PATH: &str = "/api/v2/image/upload";
/// A short-lived job token; api3 answers it with "Login expired", api2 serves it.
pub(crate) const JOB_TOKEN_PREFIX: &str = "jt-";

/// Go `QoderRegionOf`: anything that is not a CN deployment is intl.
pub(crate) fn region_of(provider_id: &str) -> Region {
    if matches!(provider_id, "qoder-cn" | "qoder-team") {
        Region::Cn
    } else {
        Region::Intl
    }
}

pub fn region(provider: &str, configured_url: &str) -> Region {
    if region_of(provider) == Region::Cn || configured_url.contains("qoder.com.cn") {
        Region::Cn
    } else {
        Region::Intl
    }
}

/// Go `qoderProviderIDForRegion`: the endpoint table is keyed by provider id, never by region.
pub(crate) fn provider_id_for_region(region: Region) -> &'static str {
    match region {
        Region::Cn => "qoder-cn",
        Region::Intl => "qoder",
    }
}

/// Go `QoderEndpoints`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Endpoints {
    pub job_token_exchange_url: &'static str,
    pub user_info_url: &'static str,
    pub model_list_url: &'static str,
    /// Serves job-token traffic; empty for CN, whose single gateway serves every token kind.
    pub model_list_url_alt: &'static str,
}

impl Endpoints {
    /// A job token needs the alt host; everything else uses the primary.
    pub(crate) fn model_list_url_for_token(&self, token: &str) -> &'static str {
        if token.starts_with(JOB_TOKEN_PREFIX) && !self.model_list_url_alt.is_empty() {
            self.model_list_url_alt
        } else {
            self.model_list_url
        }
    }
}

/// Go `QoderEndpointsFor`.
pub(crate) fn endpoints_for(provider_id: &str) -> Endpoints {
    match region_of(provider_id) {
        Region::Cn => Endpoints {
            job_token_exchange_url: "https://openapi.qoder.com.cn/api/v1/jobToken/exchange",
            user_info_url: "https://openapi.qoder.com.cn/api/v1/userinfo",
            model_list_url: "https://gateway.qoder.com.cn/algo/api/v2/model/list",
            model_list_url_alt: "",
        },
        Region::Intl => Endpoints {
            job_token_exchange_url: "https://openapi.qoder.sh/api/v1/jobToken/exchange",
            user_info_url: "https://openapi.qoder.sh/api/v1/userinfo",
            model_list_url: "https://api3.qoder.sh/algo/api/v2/model/list",
            model_list_url_alt: "https://api2.qoder.sh/algo/api/v2/model/list",
        },
    }
}

pub(crate) fn chat_url(region: Region, token: &str, override_url: Option<&str>) -> String {
    let base = override_url
        .filter(|url| !url.trim().is_empty())
        .map(str::trim)
        .map(str::to_owned)
        .unwrap_or_else(|| {
            format!(
                "https://{}/algo{CHAT_SIG_PATH}",
                inference_host(region, token)
            )
        });
    format!("{base}?FetchKeys=llm_model_result&AgentId=agent_common&Encode=1")
}

/// Go `qoderInferenceHost`.
pub(crate) fn inference_host(region: Region, token: &str) -> &'static str {
    match region {
        Region::Cn => "gateway.qoder.com.cn",
        Region::Intl if token.starts_with(JOB_TOKEN_PREFIX) => "api2.qoder.sh",
        Region::Intl => "api3.qoder.sh",
    }
}

pub fn endpoints(region: Region) -> (&'static str, &'static str, &'static str) {
    let table = endpoints_for(provider_id_for_region(region));
    (
        table.job_token_exchange_url,
        table.user_info_url,
        table.model_list_url,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn qoder_host_selection_respects_region_and_job_token() {
        assert_eq!(inference_host(Region::Intl, "jt-token"), "api2.qoder.sh");
        assert_eq!(inference_host(Region::Intl, "dt-token"), "api3.qoder.sh");
        assert_eq!(
            inference_host(Region::Cn, "jt-token"),
            "gateway.qoder.com.cn"
        );
        assert_eq!(region("qoder-team", ""), Region::Cn);
    }
}
