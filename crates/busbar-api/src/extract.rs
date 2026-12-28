//! Go-compatible request extractors: a malformed JSON body answers 400 with the
//! OpenAI-style error envelope instead of axum's default 422/415.

use axum::{
    extract::{FromRequest, Request},
    http::StatusCode,
    response::{IntoResponse, Response},
};
use serde::{Serialize, de::DeserializeOwned};

use crate::media::error_json::json_error;

pub struct Json<T>(pub T);

impl<T, S> FromRequest<S> for Json<T>
where
    T: DeserializeOwned,
    S: Send + Sync,
{
    type Rejection = Response;

    async fn from_request(req: Request, state: &S) -> Result<Self, Self::Rejection> {
        // Go decodes the body regardless of Content-Type, so the header is not checked.
        let bytes = axum::body::Bytes::from_request(req, state)
            .await
            .map_err(|_| json_error(StatusCode::BAD_REQUEST, "failed to read body"))?;
        serde_json::from_slice(&bytes)
            .map(Json)
            .map_err(|_| json_error(StatusCode::BAD_REQUEST, "invalid JSON"))
    }
}

impl<T: Serialize> IntoResponse for Json<T> {
    fn into_response(self) -> Response {
        axum::Json(self.0).into_response()
    }
}
