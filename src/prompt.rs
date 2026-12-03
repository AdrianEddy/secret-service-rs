//! The prompt the service hands back instead of completing a call, which the crate shows or
//! dismisses.

use crate::error::Error;
use crate::proxy::prompt::PromptProxy;
use crate::ss::SS_DBUS_NAME;
use crate::util::handle_signal;

use futures_util::StreamExt;
use zbus::{
    proxy::CacheProperties,
    zvariant::{OwnedObjectPath, OwnedValue},
};

/// A prompt the Secret Service asks for before it completes an operation: the one implementation
/// behind every prompt of the crate. Its result is untyped, as the `Completed` signal carries it,
/// because each operation completes with its own (a creation with the new object's path): the
/// public type built on it gives the result its type ([`CreatePrompt`](crate::CreatePrompt)).
///
/// The service completes the operation only if the prompt is shown ([`prompt`](Self::prompt))
/// and the user accepts it. [`dismiss`](Self::dismiss) withdraws it without showing anything, and
/// the operation doesn't happen.
#[must_use = "the service acts only once the prompt is shown; dismiss it to withdraw it"]
pub(crate) struct Prompt {
    /// The connection the service handed the prompt back on.
    pub(crate) conn: zbus::Connection,
    path: OwnedObjectPath,
}

impl Prompt {
    pub(crate) fn new(conn: zbus::Connection, path: OwnedObjectPath) -> Self {
        Prompt { conn, path }
    }

    /// Shows the prompt (`Prompt.Prompt`) over the window `window_id` names (the platform's
    /// window identifier as text, or "" for none), waits until the user accepts or dismisses it,
    /// and returns the operation's result.
    ///
    /// # Errors
    ///
    /// [`Error::Prompt`] when the prompt is dismissed, [`Error::PromptDisconnected`] when the
    /// connection closes before it completes, or the failure of a D-Bus call.
    pub(crate) async fn prompt(self, window_id: &str) -> Result<OwnedValue, Error> {
        let proxy = self.proxy().await?;
        let mut completed = proxy.receive_completed().await?;
        proxy.prompt(window_id).await?;
        handle_signal(completed.next().await)
    }

    /// Dismisses the prompt without showing it (`Prompt.Dismiss`), so the service doesn't
    /// complete the operation.
    ///
    /// # Errors
    ///
    /// The failure of the D-Bus call.
    pub(crate) async fn dismiss(self) -> Result<(), Error> {
        Ok(self.proxy().await?.dismiss().await?)
    }

    async fn proxy(&self) -> Result<PromptProxy<'_>, Error> {
        Ok(PromptProxy::builder(&self.conn)
            .destination(SS_DBUS_NAME)?
            .path(&self.path)?
            .cache_properties(CacheProperties::No)
            .build()
            .await?)
    }
}
