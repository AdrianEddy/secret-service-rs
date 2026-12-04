use super::item::Item;
use super::prompt::Prompt;
use crate::error::Error;
use crate::proxy::collection::CollectionProxyBlocking;
use crate::proxy::service::ServiceProxyBlocking;
use crate::session::Session;
use crate::ss::{SS_DBUS_NAME, SS_ITEM_ATTRIBUTES, SS_ITEM_LABEL};
use crate::util::{
    LockAction, NO_WINDOW_ID, exec_prompt_blocking, format_secret, lock_or_unlock_blocking,
};

use std::collections::HashMap;
use zbus::{
    proxy::CacheProperties,
    zvariant::{Dict, OwnedObjectPath, Value},
};

// Collection struct.
// Should always be created from the SecretService entry point,
// whether through a new collection or a collection search
pub struct Collection<'a> {
    conn: zbus::blocking::Connection,
    session: &'a Session,
    pub collection_path: OwnedObjectPath,
    collection_proxy: CollectionProxyBlocking<'a>,
    service_proxy: &'a ServiceProxyBlocking<'a>,
}

impl<'a> Collection<'a> {
    pub(crate) fn new(
        conn: zbus::blocking::Connection,
        session: &'a Session,
        service_proxy: &'a ServiceProxyBlocking,
        collection_path: OwnedObjectPath,
    ) -> Result<Self, Error> {
        let collection_proxy = CollectionProxyBlocking::builder(&conn)
            .destination(SS_DBUS_NAME)?
            .path(collection_path.clone())?
            .cache_properties(CacheProperties::No)
            .build()?;
        Ok(Collection {
            conn,
            session,
            collection_path,
            collection_proxy,
            service_proxy,
        })
    }

    pub fn is_locked(&self) -> Result<bool, Error> {
        Ok(self.collection_proxy.locked()?)
    }

    pub fn ensure_unlocked(&self) -> Result<(), Error> {
        if self.is_locked()? {
            Err(Error::Locked)
        } else {
            Ok(())
        }
    }

    pub fn unlock(&self) -> Result<(), Error> {
        lock_or_unlock_blocking(
            self.conn.clone(),
            self.service_proxy,
            &self.collection_path,
            LockAction::Unlock,
        )
    }

    pub fn lock(&self) -> Result<(), Error> {
        lock_or_unlock_blocking(
            self.conn.clone(),
            self.service_proxy,
            &self.collection_path,
            LockAction::Lock,
        )
    }

    /// Deletes dbus object, but struct instance still exists (current implementation)
    pub fn delete(&self) -> Result<(), Error> {
        // ensure_unlocked handles prompt for unlocking if necessary
        self.ensure_unlocked()?;
        let prompt_path = self.collection_proxy.delete()?;

        // "/" means no prompt necessary
        if prompt_path.as_str() != "/" {
            exec_prompt_blocking(self.conn.clone(), &prompt_path)?;
        }

        Ok(())
    }

    pub fn get_all_items(&'a self) -> Result<Vec<Item<'a>>, Error> {
        let items = self.collection_proxy.items()?;

        // map array of item paths to Item
        let res = items
            .into_iter()
            .map(|item_path| {
                Item::new(
                    self.conn.clone(),
                    self.session,
                    self.service_proxy,
                    item_path.into(),
                )
            })
            .collect::<Result<_, _>>()?;

        Ok(res)
    }

    pub fn search_items(&'a self, attributes: HashMap<&str, &str>) -> Result<Vec<Item<'a>>, Error> {
        let items = self.collection_proxy.search_items(attributes)?;

        // map array of item paths to Item
        let res = items
            .into_iter()
            .map(|item_path| {
                Item::new(
                    self.conn.clone(),
                    self.session,
                    self.service_proxy,
                    item_path,
                )
            })
            .collect::<Result<_, _>>()?;

        Ok(res)
    }

    pub fn get_label(&self) -> Result<String, Error> {
        Ok(self.collection_proxy.label()?)
    }

    pub fn set_label(&self, new_label: &str) -> Result<(), Error> {
        Ok(self.collection_proxy.set_label(new_label)?)
    }

    /// Creates an item, first showing the prompt the service may ask for and waiting until the user
    /// answers it.
    ///
    /// [`create_item_unprompted`](Self::create_item_unprompted) hands that prompt back instead.
    ///
    /// # Errors
    ///
    /// Those of [`create_item_unprompted`](Self::create_item_unprompted) and, when the service asks
    /// for a prompt, those of [`CreatePrompt::prompt`]: [`Error::Prompt`] when the prompt is
    /// dismissed or completes with `/` (no item was created).
    pub fn create_item(
        &'a self,
        label: &str,
        attributes: HashMap<&str, &str>,
        secret: &[u8],
        replace: bool,
        content_type: &str,
    ) -> Result<Item<'a>, Error> {
        match self.create_item_unprompted(label, attributes, secret, replace, content_type)? {
            Created::Item(item) => Ok(item),
            Created::Prompt(prompt) => prompt.prompt(NO_WINDOW_ID),
        }
    }

    /// Creates an item as [`create_item`](Self::create_item) does, but when the service asks for a
    /// prompt first (`CreateItem` answers with one instead of the item), hands it back as
    /// [`Created::Prompt`] rather than showing it. The caller shows it ([`CreatePrompt::prompt`],
    /// which returns the item) or dismisses it ([`CreatePrompt::dismiss`]), so a caller that may
    /// not prompt never waits on one.
    ///
    /// # Errors
    ///
    /// [`Error::NoResult`] when the service answers with neither the item nor a prompt (both `/`,
    /// the path the Secret Service uses for no object), or the failure of a D-Bus call.
    pub fn create_item_unprompted(
        &'a self,
        label: &str,
        attributes: HashMap<&str, &str>,
        secret: &[u8],
        replace: bool,
        content_type: &str,
    ) -> Result<Created<'a>, Error> {
        let secret_struct = format_secret(self.session, secret, content_type)?;

        let mut properties: HashMap<&str, Value> = HashMap::new();
        let attributes: Dict = attributes.into();

        properties.insert(SS_ITEM_LABEL, label.into());
        properties.insert(SS_ITEM_ATTRIBUTES, attributes.into());

        let created_item = self
            .collection_proxy
            .create_item(properties, secret_struct, replace)?;

        // The item "/": the service creates the item only once its prompt is shown and accepted.
        if created_item.item.as_str() == "/" {
            // The prompt "/" too: the service neither created the item nor asks for a prompt.
            if created_item.prompt.as_str() == "/" {
                return Err(Error::NoResult);
            }
            return Ok(Created::Prompt(CreatePrompt {
                prompt: Prompt::new(self.conn.clone(), created_item.prompt),
                session: self.session,
                service_proxy: self.service_proxy,
            }));
        }

        Ok(Created::Item(Item::new(
            self.conn.clone(),
            self.session,
            self.service_proxy,
            created_item.item,
        )?))
    }
}

/// What [`Collection::create_item_unprompted`] got from the service.
#[must_use = "this `Created` may be a `Prompt`, which must be shown or dismissed"]
pub enum Created<'a> {
    /// The item, created.
    Item(Item<'a>),
    /// The prompt the service asks the caller to show first: it creates the item only once the
    /// user accepts it.
    Prompt(CreatePrompt<'a>),
}

/// The prompt the service asks the caller to show before it creates an item, which
/// [`Collection::create_item_unprompted`] hands back as [`Created::Prompt`].
///
/// The service creates the item only if the prompt is shown ([`prompt`](Self::prompt)) and the
/// user accepts it. [`dismiss`](Self::dismiss) withdraws it without showing anything, and no item
/// is created.
#[must_use = "the item is created only once the prompt is shown; dismiss it to withdraw it"]
pub struct CreatePrompt<'a> {
    prompt: Prompt,
    session: &'a Session,
    service_proxy: &'a ServiceProxyBlocking<'a>,
}

impl<'a> CreatePrompt<'a> {
    /// Shows the prompt (`Prompt.Prompt`) over the window `window_id` names (the platform's
    /// window identifier as text, or "" for none), waits until the user accepts or dismisses it,
    /// and returns the item it created.
    ///
    /// # Errors
    ///
    /// [`Error::Prompt`] when the prompt is dismissed, or completes with `/` (no item: the path
    /// the Secret Service uses for no object, so nothing was created, as when it is dismissed),
    /// [`Error::PromptDisconnected`] when the connection closes before it completes,
    /// [`Error::Zvariant`] when it completes with no object path, or the failure of a D-Bus call.
    pub fn prompt(self, window_id: &str) -> Result<Item<'a>, Error> {
        let conn = self.prompt.conn.clone();
        let item_path = OwnedObjectPath::try_from(self.prompt.prompt(window_id)?)?;
        // "/": the prompt completed without creating the item, which is its dismissal.
        if item_path.as_str() == "/" {
            return Err(Error::Prompt);
        }
        Item::new(conn, self.session, self.service_proxy, item_path)
    }

    /// Dismisses the prompt without showing it (`Prompt.Dismiss`), so the service creates no
    /// item.
    ///
    /// # Errors
    ///
    /// The failure of the D-Bus call.
    pub fn dismiss(self) -> Result<(), Error> {
        self.prompt.dismiss()
    }
}

#[cfg(test)]
mod test {
    use crate::blocking::*;

    #[test]
    fn should_create_collection_struct() {
        let ss = SecretService::connect(EncryptionType::Plain).unwrap();
        let _ = ss.get_default_collection().unwrap();
        // tested under SecretService struct
    }

    #[test]
    fn should_check_if_collection_locked() {
        let ss = SecretService::connect(EncryptionType::Plain).unwrap();
        let collection = ss.get_default_collection().unwrap();
        let _ = collection.is_locked().unwrap();
    }

    #[test]
    #[ignore] // should unignore this test this manually, otherwise will constantly prompt during tests.
    fn should_lock_and_unlock() {
        let ss = SecretService::connect(EncryptionType::Plain).unwrap();
        let collection = ss.get_default_collection().unwrap();
        let locked = collection.is_locked().unwrap();
        if locked {
            collection.unlock().unwrap();
            collection.ensure_unlocked().unwrap();
            assert!(!collection.is_locked().unwrap());
            collection.lock().unwrap();
            assert!(collection.is_locked().unwrap());
        } else {
            collection.lock().unwrap();
            assert!(collection.is_locked().unwrap());
            collection.unlock().unwrap();
            collection.ensure_unlocked().unwrap();
            assert!(!collection.is_locked().unwrap());
        }
    }

    #[test]
    #[ignore]
    fn should_delete_collection() {
        let ss = SecretService::connect(EncryptionType::Plain).unwrap();
        let collections = ss.get_all_collections().unwrap();
        let count_before = collections.len();
        for collection in collections {
            let collection_path = &*collection.collection_path;
            if collection_path.contains("Test") {
                collection.unlock().unwrap();
                collection.delete().unwrap();
            }
        }
        //double check after
        let collections = ss.get_all_collections().unwrap();
        assert!(
            collections.len() < count_before,
            "collections before delete {count_before}",
        )
    }

    #[test]
    fn should_get_all_items() {
        let ss = SecretService::connect(EncryptionType::Plain).unwrap();
        let collection = ss.get_default_collection().unwrap();
        collection.get_all_items().unwrap();
    }

    #[test]
    fn should_search_items() {
        let ss = SecretService::connect(EncryptionType::Plain).unwrap();
        let collection = ss.get_default_collection().unwrap();

        // Create an item
        let item = collection
            .create_item(
                "test",
                HashMap::from([("test_attributes_in_collection", "test")]),
                b"test_secret",
                false,
                "text/plain",
            )
            .unwrap();

        // handle empty vec search
        collection.search_items(HashMap::new()).unwrap();

        // handle no result
        let bad_search = collection
            .search_items(HashMap::from([("test_bad", "test")]))
            .unwrap();
        assert_eq!(bad_search.len(), 0);

        // handle correct search for item and compare
        let search_item = collection
            .search_items(HashMap::from([("test_attributes_in_collection", "test")]))
            .unwrap();

        assert_eq!(item.item_path, search_item[0].item_path);
        item.delete().unwrap();
    }

    #[test]
    #[ignore]
    fn should_get_and_set_collection_label() {
        let ss = SecretService::connect(EncryptionType::Plain).unwrap();
        let collection = ss.get_default_collection().unwrap();
        let label = collection.get_label().unwrap();
        assert_eq!(label, "Login");

        // Set label to test and check
        collection.unlock().unwrap();
        collection.set_label("Test").unwrap();
        let label = collection.get_label().unwrap();
        assert_eq!(label, "Test");

        // Reset label to original and test
        collection.unlock().unwrap();
        collection.set_label("Login").unwrap();
        let label = collection.get_label().unwrap();
        assert_eq!(label, "Login");

        collection.lock().unwrap();
    }

    #[test]
    fn should_get_collection_by_path() {
        let path: OwnedObjectPath;
        let label: String;
        // get the default collection on one blocking call, remember its path and label
        {
            let ss = SecretService::connect(EncryptionType::Plain).unwrap();
            let collection = ss.get_default_collection().unwrap();
            label = collection.get_label().unwrap();
            path = collection.collection_path.clone();
        }
        // get collection by path on another blocking call, check that the label is the same
        {
            let ss = SecretService::connect(EncryptionType::Plain).unwrap();
            let collection_prime = ss.get_collection_by_path(path).unwrap();
            let label_prime = collection_prime.get_label().unwrap();
            assert_eq!(label, label_prime);
        }
    }
}
