//! Chromium's cookie-encryption secret from the Linux login keyring (Go `browsercookies/keyring_dbus.go`).
//!
//! The `secret-tool` command is asked first; the Secret Service D-Bus interface is the fallback for
//! a desktop that has a working keyring but not libsecret's tools.

/// Application names the keyring is asked under, in Go's order.
const KEYRING_APPS: [&str; 7] = ["chrome", "brave", "chromium", "microsoft-edge", "vivaldi", "opera", "arc"];

/// Every distinct non-empty secret the keyring holds for a known browser.
pub(super) fn secrets() -> Vec<String> {
    let mut found: Vec<String> = Vec::new();
    for app in KEYRING_APPS {
        let secret = secret_tool(app).or_else(|| dbus::secret(app));
        if let Some(secret) = secret.filter(|secret| !secret.is_empty() && !found.contains(secret)) {
            found.push(secret);
        }
    }
    found
}

fn secret_tool(app: &str) -> Option<String> {
    let output = std::process::Command::new("secret-tool")
        .args(["lookup", "application", app])
        .output()
        .ok()
        .filter(|output| output.status.success())?;
    String::from_utf8(output.stdout).ok()
}

#[cfg(all(unix, not(target_os = "macos")))]
mod dbus {
    use std::{collections::HashMap, time::Duration};
    use zbus::{
        Connection, OwnedObjectPath, OwnedVariant, Variant,
        zvariant::{DynamicType, Type},
    };

    const SERVICE: &str = "org.freedesktop.secrets";
    const OBJECT: &str = "/org/freedesktop/secrets";
    /// The default-alias collection first (KDE's wallet is not called `login`), then Go's `login`.
    const COLLECTIONS: [&str; 2] = [
        "/org/freedesktop/secrets/aliases/default",
        "/org/freedesktop/secrets/collection/login",
    ];
    /// A locked keyring prompts for a password nobody can see; the lookup must not hang on it.
    const LOOKUP_TIMEOUT: Duration = Duration::from_secs(20);

    /// Runs on its own thread: callers may already sit inside a tokio runtime, which cannot be
    /// re-entered with `block_on`.
    pub(super) fn secret(app: &str) -> Option<String> {
        std::thread::scope(|scope| {
            scope
                .spawn(|| {
                    let runtime = tokio::runtime::Builder::new_current_thread()
                        .enable_all()
                        .build()
                        .ok()?;
                    runtime
                        .block_on(async { tokio::time::timeout(LOOKUP_TIMEOUT, lookup(app)).await })
                        .ok()
                        .flatten()
                })
                .join()
                .ok()
                .flatten()
        })
    }

    async fn call<B, R>(
        conn: &Connection,
        path: &str,
        interface: &str,
        method: &str,
        body: &B,
    ) -> Option<R>
    where
        B: serde::Serialize + DynamicType,
        R: serde::de::DeserializeOwned + Type,
    {
        let reply = conn
            .call_method(Some(SERVICE), path, Some(interface), method, body)
            .await
            .ok()?;
        reply.body().deserialize::<R>().ok()
    }

    async fn lookup(app: &str) -> Option<String> {
        let conn = Connection::session().await.ok()?;
        // The "plain" algorithm sends the secret as is over the session bus, as Go does.
        let (_output, session): (OwnedVariant, OwnedObjectPath) = call(
            &conn,
            OBJECT,
            "org.freedesktop.Secret.Service",
            "OpenSession",
            &("plain", Variant::from("")),
        )
        .await?;
        for collection in COLLECTIONS {
            let items: Vec<OwnedObjectPath> = call(
                &conn,
                collection,
                "org.freedesktop.Secret.Collection",
                "SearchItems",
                &HashMap::<String, String>::new(),
            )
            .await
            .unwrap_or_default();
            for item in items {
                if !belongs_to(&conn, &item, app).await {
                    continue;
                }
                let secret: Option<(OwnedObjectPath, Vec<u8>, Vec<u8>, String)> = call(
                    &conn,
                    item.as_str(),
                    "org.freedesktop.Secret.Item",
                    "GetSecret",
                    &(&session,),
                )
                .await;
                if let Some((_, _, value, _)) = secret
                    && !value.is_empty()
                {
                    return Some(String::from_utf8_lossy(&value).into_owned());
                }
            }
        }
        None
    }

    /// Items are matched on their attributes, not their user-editable label; both the older
    /// `application` and the newer `app_id` spellings are in use.
    async fn belongs_to(conn: &Connection, item: &OwnedObjectPath, app: &str) -> bool {
        let attributes: Option<OwnedVariant> = call(
            conn,
            item.as_str(),
            "org.freedesktop.DBus.Properties",
            "Get",
            &("org.freedesktop.Secret.Item", "Attributes"),
        )
        .await;
        let Some(Ok(attributes)) = attributes.map(HashMap::<String, String>::try_from) else {
            return false;
        };
        ["application", "app_id"]
            .iter()
            .any(|key| attributes.get(*key).is_some_and(|value| value == app))
    }
}

#[cfg(not(all(unix, not(target_os = "macos"))))]
mod dbus {
    pub(super) fn secret(_app: &str) -> Option<String> {
        None
    }
}
