//! `Collection::create_item_unprompted`, `Created` and `CreatePrompt`, async and blocking.
//!
//! Most tests run against a fake Secret Service on a peer-to-peer connection, whose `CreateItem`
//! answers with a prompt (as KeePassXC's does) or with the item: a handed-back prompt is never
//! shown unless the caller shows it, dismissing it shows nothing, showing it returns the item, and
//! `create_item` shows it itself. A prompt that completes with `/`, no item, is a dismissal, and
//! an answer with neither the item nor a prompt is no result. Two run against the session's
//! Secret Service, as the crate's other tests do (GNOME Keyring in CI, whose unlocked collection
//! creates the item at once).

#![cfg(unix)]

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use secret_service::{Created, EncryptionType, Error, SecretService};
use zbus::object_server::SignalEmitter;
use zbus::zvariant::{ObjectPath, OwnedObjectPath, OwnedValue, Value};
use zbus::{ObjectServer, fdo, interface};

const SERVICE: &str = "/org/freedesktop/secrets";
const COLLECTION: &str = "/org/freedesktop/secrets/collection/login";
const SESSION: &str = "/org/freedesktop/secrets/session/1";
const PROMPT: &str = "/org/freedesktop/secrets/prompt/1";
const ITEM: &str = "/org/freedesktop/secrets/collection/login/1";

/// The calls the fake answered, in order.
type Calls = Arc<Mutex<Vec<String>>>;

fn path(path: &'static str) -> OwnedObjectPath {
    ObjectPath::from_static_str_unchecked(path).into()
}

/// The fake's `org.freedesktop.Secret.Service`: plain sessions, and the `default` alias.
struct Service;

#[interface(name = "org.freedesktop.Secret.Service")]
impl Service {
    fn open_session(
        &self,
        algorithm: &str,
        _input: Value<'_>,
    ) -> fdo::Result<(Value<'static>, OwnedObjectPath)> {
        match algorithm {
            "plain" => Ok((Value::from(""), path(SESSION))),
            other => Err(fdo::Error::NotSupported(other.to_owned())),
        }
    }

    fn read_alias(&self, name: &str) -> OwnedObjectPath {
        path(if name == "default" { COLLECTION } else { "/" })
    }
}

/// How the fake's `CreateItem` answers.
#[derive(Clone, Copy)]
enum Answer {
    /// With the item, created at once.
    Item,
    /// With a prompt, which completes with the item once shown.
    Prompt,
    /// With a prompt, which completes with `/` once shown: no item.
    PromptWithoutItem,
    /// With neither the item nor a prompt (`/` for both), which no service should answer.
    Nothing,
}

/// The fake's default collection, whose `CreateItem` answers as `answer` says.
struct Collection {
    answer: Answer,
    calls: Calls,
}

#[interface(name = "org.freedesktop.Secret.Collection")]
impl Collection {
    async fn create_item(
        &self,
        #[zbus(object_server)] server: &ObjectServer,
        properties: HashMap<String, OwnedValue>,
        _secret: (OwnedObjectPath, Vec<u8>, Vec<u8>, String),
        replace: bool,
    ) -> fdo::Result<(OwnedObjectPath, OwnedObjectPath)> {
        let label = properties
            .get("org.freedesktop.Secret.Item.Label")
            .and_then(|label| <&str>::try_from(&**label).ok())
            .unwrap_or_default();
        self.calls
            .lock()
            .unwrap()
            .push(format!("CreateItem({label}, replace: {replace})"));
        let item = match self.answer {
            Answer::Item => return Ok((path(ITEM), path("/"))),
            Answer::Nothing => return Ok((path("/"), path("/"))),
            Answer::Prompt => ITEM,
            Answer::PromptWithoutItem => "/",
        };
        let calls = Arc::clone(&self.calls);
        server.at(PROMPT, Prompt { calls, item }).await?;
        Ok((path("/"), path(PROMPT)))
    }
}

/// The prompt the fake's `CreateItem` hands out: shown, it completes with `item`; dismissed, with
/// nothing.
struct Prompt {
    calls: Calls,
    item: &'static str,
}

#[interface(name = "org.freedesktop.Secret.Prompt")]
impl Prompt {
    async fn prompt(
        &self,
        window_id: &str,
        #[zbus(signal_emitter)] emitter: SignalEmitter<'_>,
    ) -> fdo::Result<()> {
        self.calls
            .lock()
            .unwrap()
            .push(format!("Prompt({window_id})"));
        let item = ObjectPath::from_static_str_unchecked(self.item);
        Self::completed(&emitter, false, Value::from(item)).await?;
        Ok(())
    }

    async fn dismiss(&self, #[zbus(signal_emitter)] emitter: SignalEmitter<'_>) -> fdo::Result<()> {
        self.calls.lock().unwrap().push("Dismiss".to_owned());
        Self::completed(&emitter, true, Value::from("")).await?;
        Ok(())
    }

    #[zbus(signal)]
    async fn completed(
        emitter: &SignalEmitter<'_>,
        dismissed: bool,
        result: Value<'_>,
    ) -> zbus::Result<()>;
}

/// Connection builders for the two ends of a new socket pair, of the runtime's own socket type.
#[cfg(feature = "rt-tokio")]
fn socket_pair() -> (
    zbus::connection::Builder<'static>,
    zbus::connection::Builder<'static>,
) {
    let (one, other) = tokio::net::UnixStream::pair().unwrap();
    (
        zbus::connection::Builder::unix_stream(one),
        zbus::connection::Builder::unix_stream(other),
    )
}

/// Connection builders for the two ends of a new socket pair, of the runtime's own socket type.
#[cfg(not(feature = "rt-tokio"))]
fn socket_pair() -> (
    zbus::connection::Builder<'static>,
    zbus::connection::Builder<'static>,
) {
    let (one, other) = std::os::unix::net::UnixStream::pair().unwrap();
    (
        zbus::connection::Builder::async_io_unix_stream(one),
        zbus::connection::Builder::async_io_unix_stream(other),
    )
}

/// The fake on one end of a socket pair and a client connection on the other, both made on a
/// runtime of their own: the async tests run on it, and the blocking tests' calls reach the
/// connections' tasks there.
struct Fake {
    client: zbus::Connection,
    _server: zbus::Connection,
    calls: Calls,
    runtime: tokio::runtime::Runtime,
}

impl Fake {
    fn start(answer: Answer) -> Fake {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .unwrap();
        let calls = Calls::default();
        let collection = Collection {
            answer,
            calls: Arc::clone(&calls),
        };
        let (client, server) = runtime.block_on(async {
            let (server, client) = socket_pair();
            let server = server
                .server(zbus::Guid::generate())
                .unwrap()
                .p2p()
                .serve_at(SERVICE, Service)
                .unwrap()
                .serve_at(COLLECTION, collection)
                .unwrap()
                .build();
            let client = client.p2p().build();
            let (server, client) = tokio::try_join!(server, client).unwrap();
            (client, server)
        });
        Fake {
            client,
            _server: server,
            calls,
            runtime,
        }
    }

    fn calls(&self) -> Vec<String> {
        self.calls.lock().unwrap().clone()
    }

    fn blocking<'a>(&self) -> secret_service::blocking::SecretService<'a> {
        let conn = zbus::blocking::Connection::from(self.client.clone());
        secret_service::blocking::SecretService::connect_with_existing(EncryptionType::Plain, conn)
            .unwrap()
    }
}

fn attributes() -> HashMap<&'static str, &'static str> {
    HashMap::from([("test_unprompted", "1")])
}

const CREATED: &str = "CreateItem(unprompted, replace: true)";

#[test]
fn handed_back_prompt_is_never_shown_and_dismissed_creates_nothing() {
    let fake = Fake::start(Answer::Prompt);
    fake.runtime.block_on(async {
        let ss = SecretService::connect_with_existing(EncryptionType::Plain, fake.client.clone())
            .await
            .unwrap();
        let collection = ss.get_default_collection().await.unwrap();
        let created = collection
            .create_item_unprompted("unprompted", attributes(), b"secret", true, "text/plain")
            .await
            .unwrap();
        let Created::Prompt(prompt) = created else {
            panic!("the fake asks for a prompt");
        };
        assert_eq!(fake.calls(), [CREATED]);
        prompt.dismiss().await.unwrap();
        assert_eq!(fake.calls(), [CREATED, "Dismiss"]);
    });
}

#[test]
fn handed_back_prompt_shown_returns_the_item() {
    let fake = Fake::start(Answer::Prompt);
    fake.runtime.block_on(async {
        let ss = SecretService::connect_with_existing(EncryptionType::Plain, fake.client.clone())
            .await
            .unwrap();
        let collection = ss.get_default_collection().await.unwrap();
        let created = collection
            .create_item_unprompted("unprompted", attributes(), b"secret", true, "text/plain")
            .await
            .unwrap();
        let Created::Prompt(prompt) = created else {
            panic!("the fake asks for a prompt");
        };
        let item = prompt.prompt("window-7").await.unwrap();
        assert_eq!(item.item_path, path(ITEM));
        assert_eq!(fake.calls(), [CREATED, "Prompt(window-7)"]);
    });
}

#[test]
fn create_item_shows_the_prompt_itself() {
    let fake = Fake::start(Answer::Prompt);
    fake.runtime.block_on(async {
        let ss = SecretService::connect_with_existing(EncryptionType::Plain, fake.client.clone())
            .await
            .unwrap();
        let collection = ss.get_default_collection().await.unwrap();
        let item = collection
            .create_item("unprompted", attributes(), b"secret", true, "text/plain")
            .await
            .unwrap();
        assert_eq!(item.item_path, path(ITEM));
        assert_eq!(fake.calls(), [CREATED, "Prompt()"]);
    });
}

#[test]
fn item_created_at_once_is_handed_back() {
    let fake = Fake::start(Answer::Item);
    fake.runtime.block_on(async {
        let ss = SecretService::connect_with_existing(EncryptionType::Plain, fake.client.clone())
            .await
            .unwrap();
        let collection = ss.get_default_collection().await.unwrap();
        let created = collection
            .create_item_unprompted("unprompted", attributes(), b"secret", true, "text/plain")
            .await
            .unwrap();
        let Created::Item(item) = created else {
            panic!("the fake creates the item at once");
        };
        assert_eq!(item.item_path, path(ITEM));
        assert_eq!(fake.calls(), [CREATED]);
    });
}

#[test]
fn prompt_completed_without_the_item_is_a_dismissal() {
    let fake = Fake::start(Answer::PromptWithoutItem);
    fake.runtime.block_on(async {
        let ss = SecretService::connect_with_existing(EncryptionType::Plain, fake.client.clone())
            .await
            .unwrap();
        let collection = ss.get_default_collection().await.unwrap();
        let created = collection
            .create_item_unprompted("unprompted", attributes(), b"secret", true, "text/plain")
            .await
            .unwrap();
        let Created::Prompt(prompt) = created else {
            panic!("the fake asks for a prompt");
        };
        let Err(error) = prompt.prompt("window-7").await else {
            panic!("the prompt completed with no item");
        };
        assert!(matches!(error, Error::Prompt), "{error:?}");
        assert_eq!(fake.calls(), [CREATED, "Prompt(window-7)"]);
    });
}

#[test]
fn neither_item_nor_prompt_is_no_result() {
    let fake = Fake::start(Answer::Nothing);
    fake.runtime.block_on(async {
        let ss = SecretService::connect_with_existing(EncryptionType::Plain, fake.client.clone())
            .await
            .unwrap();
        let collection = ss.get_default_collection().await.unwrap();
        let Err(error) = collection
            .create_item_unprompted("unprompted", attributes(), b"secret", true, "text/plain")
            .await
        else {
            panic!("the fake answered with neither the item nor a prompt");
        };
        assert!(matches!(error, Error::NoResult), "{error:?}");
        assert_eq!(fake.calls(), [CREATED]);
    });
}

#[test]
fn blocking_handed_back_prompt_dismissed_creates_nothing() {
    let fake = Fake::start(Answer::Prompt);
    let ss = fake.blocking();
    let collection = ss.get_default_collection().unwrap();
    let created = collection
        .create_item_unprompted("unprompted", attributes(), b"secret", true, "text/plain")
        .unwrap();
    let secret_service::blocking::Created::Prompt(prompt) = created else {
        panic!("the fake asks for a prompt");
    };
    assert_eq!(fake.calls(), [CREATED]);
    prompt.dismiss().unwrap();
    assert_eq!(fake.calls(), [CREATED, "Dismiss"]);
}

#[test]
fn blocking_handed_back_prompt_shown_returns_the_item() {
    let fake = Fake::start(Answer::Prompt);
    let ss = fake.blocking();
    let collection = ss.get_default_collection().unwrap();
    let created = collection
        .create_item_unprompted("unprompted", attributes(), b"secret", true, "text/plain")
        .unwrap();
    let secret_service::blocking::Created::Prompt(prompt) = created else {
        panic!("the fake asks for a prompt");
    };
    let item = prompt.prompt("window-7").unwrap();
    assert_eq!(item.item_path, path(ITEM));
    assert_eq!(fake.calls(), [CREATED, "Prompt(window-7)"]);
}

#[test]
fn blocking_create_item_shows_the_prompt_itself() {
    let fake = Fake::start(Answer::Prompt);
    let ss = fake.blocking();
    let collection = ss.get_default_collection().unwrap();
    let item = collection
        .create_item("unprompted", attributes(), b"secret", true, "text/plain")
        .unwrap();
    assert_eq!(item.item_path, path(ITEM));
    assert_eq!(fake.calls(), [CREATED, "Prompt()"]);
}

#[test]
fn blocking_item_created_at_once_is_handed_back() {
    let fake = Fake::start(Answer::Item);
    let ss = fake.blocking();
    let collection = ss.get_default_collection().unwrap();
    let created = collection
        .create_item_unprompted("unprompted", attributes(), b"secret", true, "text/plain")
        .unwrap();
    let secret_service::blocking::Created::Item(item) = created else {
        panic!("the fake creates the item at once");
    };
    assert_eq!(item.item_path, path(ITEM));
    assert_eq!(fake.calls(), [CREATED]);
}

#[test]
fn blocking_prompt_completed_without_the_item_is_a_dismissal() {
    let fake = Fake::start(Answer::PromptWithoutItem);
    let ss = fake.blocking();
    let collection = ss.get_default_collection().unwrap();
    let created = collection
        .create_item_unprompted("unprompted", attributes(), b"secret", true, "text/plain")
        .unwrap();
    let secret_service::blocking::Created::Prompt(prompt) = created else {
        panic!("the fake asks for a prompt");
    };
    let Err(error) = prompt.prompt("window-7") else {
        panic!("the prompt completed with no item");
    };
    assert!(matches!(error, Error::Prompt), "{error:?}");
    assert_eq!(fake.calls(), [CREATED, "Prompt(window-7)"]);
}

#[test]
fn blocking_neither_item_nor_prompt_is_no_result() {
    let fake = Fake::start(Answer::Nothing);
    let ss = fake.blocking();
    let collection = ss.get_default_collection().unwrap();
    let Err(error) = collection.create_item_unprompted(
        "unprompted",
        attributes(),
        b"secret",
        true,
        "text/plain",
    ) else {
        panic!("the fake answered with neither the item nor a prompt");
    };
    assert!(matches!(error, Error::NoResult), "{error:?}");
    assert_eq!(fake.calls(), [CREATED]);
}

#[tokio::test]
async fn provider_creates_the_item_unprompted() {
    let ss = SecretService::connect(EncryptionType::Plain).await.unwrap();
    let collection = ss.get_default_collection().await.unwrap();
    let attributes = HashMap::from([("test_unprompted", "async")]);
    let created = collection
        .create_item_unprompted("unprompted", attributes, b"secret", true, "text/plain")
        .await
        .unwrap();
    let Created::Item(item) = created else {
        panic!("the session's provider asked for a prompt");
    };
    assert_eq!(item.get_secret().await.unwrap(), b"secret");
    item.delete().await.unwrap();
}

#[test]
fn blocking_provider_creates_the_item_unprompted() {
    let ss = secret_service::blocking::SecretService::connect(EncryptionType::Plain).unwrap();
    let collection = ss.get_default_collection().unwrap();
    let attributes = HashMap::from([("test_unprompted", "blocking")]);
    let created = collection
        .create_item_unprompted("unprompted", attributes, b"secret", true, "text/plain")
        .unwrap();
    let secret_service::blocking::Created::Item(item) = created else {
        panic!("the session's provider asked for a prompt");
    };
    assert_eq!(item.get_secret().unwrap(), b"secret");
    item.delete().unwrap();
}
