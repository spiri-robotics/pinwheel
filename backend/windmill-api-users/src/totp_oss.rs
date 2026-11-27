use windmill_common::error::{Error, Result};

fn unavailable<T>() -> Result<T> {
    Err(Error::BadRequest(
        "Two-factor authentication requires a build with the private feature".to_string(),
    ))
}

pub fn service() -> axum::Router {
    axum::Router::new()
}

pub async fn check_login_code(
    _tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    _db: &windmill_common::DB,
    _email: &str,
    _code: &str,
) -> Result<bool> {
    unavailable()
}

pub async fn begin_setup(
    _db: &windmill_common::DB,
    _email: &str,
) -> Result<crate::totp::TotpSetup> {
    unavailable()
}

pub async fn finish_setup(
    _tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    _db: &windmill_common::DB,
    _email: &str,
    _code: &str,
    _author: &windmill_common::audit::AuditAuthor,
) -> Result<Option<Vec<String>>> {
    unavailable()
}

pub enum TotpChange {
    Enabled,
}

pub fn notify(_email: &str, _change: TotpChange) {}
