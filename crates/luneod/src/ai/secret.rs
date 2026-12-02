//! API keys in the Secret Service (gnome-keyring, KeePassXC …), attributes
//! `service=luneo provider=<name>`. Same items as
//! `secret-tool store --label="luneo: <name>" service luneo provider <name>`.
//! Runs on the AI worker thread (blocking D-Bus calls on the session bus).

use std::collections::HashMap;
use std::time::Duration;

use dbus::arg::{PropMap, RefArg, Variant};
use dbus::blocking::{Connection, Proxy};
use dbus::Path;

const DEST: &str = "org.freedesktop.secrets";
const SERVICE: &str = "org.freedesktop.Secret.Service";
const TIMEOUT: Duration = Duration::from_secs(5);

/// (session, parameters, value, content type)
type Secret = (Path<'static>, Vec<u8>, Vec<u8>, String);

fn open() -> Result<(Connection, Path<'static>), String> {
    let c = Connection::new_session().map_err(|e| format!("session bus: {e}"))?;
    let session = {
        let p = c.with_proxy(DEST, "/org/freedesktop/secrets", TIMEOUT);
        let (_, session): (Variant<Box<dyn RefArg>>, Path<'static>) = p
            .method_call(SERVICE, "OpenSession", ("plain", Variant(Box::new(String::new()) as Box<dyn RefArg>)))
            .map_err(|e| format!("Secret Service: {e}"))?;
        session
    };
    Ok((c, session))
}

fn service(c: &Connection) -> Proxy<'_, &Connection> {
    c.with_proxy(DEST, "/org/freedesktop/secrets", TIMEOUT)
}

fn attrs(provider: &str) -> HashMap<&str, &str> {
    HashMap::from([("service", "luneo"), ("provider", provider)])
}

/// The key of `provider`, None when there is none.
pub fn lookup(provider: &str) -> Result<Option<String>, String> {
    let (c, session) = open()?;
    let s = service(&c);
    let (unlocked, locked): (Vec<Path<'static>>, Vec<Path<'static>>) =
        s.method_call(SERVICE, "SearchItems", (attrs(provider),)).map_err(|e| format!("Secret Service: {e}"))?;
    if unlocked.is_empty() {
        if !locked.is_empty() {
            return Err("the keyring is locked: unlock it, then try again".into());
        }
        return Ok(None);
    }
    let (secrets,): (HashMap<Path<'static>, Secret>,) =
        s.method_call(SERVICE, "GetSecrets", (unlocked, session)).map_err(|e| format!("Secret Service: {e}"))?;
    let key = secrets.into_values().next().map(|s| String::from_utf8_lossy(&s.2).trim().to_string());
    Ok(key.filter(|k| !k.is_empty()))
}

/// Stores (replaces) the key of `provider` in the default collection.
pub fn store(provider: &str, key: &str) -> Result<(), String> {
    let (c, session) = open()?;
    let s = service(&c);
    let (coll,): (Path<'static>,) = s.method_call(SERVICE, "ReadAlias", ("default",)).map_err(|e| format!("Secret Service: {e}"))?;
    if coll.is_empty() || &*coll == "/" {
        return Err("no default keyring".into());
    }
    let attributes: HashMap<String, String> = attrs(provider).into_iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
    let mut props = PropMap::new();
    props.insert("org.freedesktop.Secret.Item.Label".into(), Variant(Box::new(format!("luneo: {provider}"))));
    props.insert("org.freedesktop.Secret.Item.Attributes".into(), Variant(Box::new(attributes)));
    let secret: Secret = (session, Vec::new(), key.as_bytes().to_vec(), "text/plain".into());
    let (_item, prompt): (Path<'static>, Path<'static>) = c
        .with_proxy(DEST, coll, TIMEOUT)
        .method_call("org.freedesktop.Secret.Collection", "CreateItem", (props, secret, true))
        .map_err(|e| format!("Secret Service: {e}"))?;
    if &*prompt != "/" {
        return Err("the keyring is locked: unlock it, then set the key again".into());
    }
    Ok(())
}
