//! Cookie jar shared by every request, like a browser's: Set-Cookie responses are stored
//! (redirect hops included) and sent back to matching URLs. A request with its own Cookie
//! header sends only that.

use std::cell::Cell;
use std::sync::{RwLock, RwLockReadGuard, RwLockWriteGuard};

use cookie_store::{CookieStore, RawCookie};
use reqwest::Url;
use reqwest::header::HeaderValue;

#[derive(Default)]
pub struct Jar(RwLock<CookieStore>);

tokio::task_local! {
    /// The site of the request whose scripts run, as it was before any of them: they read,
    /// set, remove and send only the cookies that site would be sent. None: no site, no
    /// cookies. Not set for a request without scripts.
    pub static OWN: Option<Url>;
    /// Around the request itself, not what its scripts send: whether a redirect took
    /// cookies along that are out of its scripts' reach.
    static FOREIGN: Cell<bool>;
}

fn within_reach(c: &cookie_store::Cookie) -> bool {
    OWN.try_with(|own| own.as_ref().is_some_and(|o| c.domain.matches(o)))
        .unwrap_or(true)
}

/// Whether `url` is on `OWN`'s host or one under it, which whoever has that host can run.
pub fn own_site(url: &str) -> bool {
    let url = Url::parse(url).ok();
    let host = url.as_ref().and_then(Url::host_str).unwrap_or_default();
    OWN.try_with(|own| {
        let own = own.as_ref().and_then(Url::host_str).unwrap_or_default();
        let under = host.strip_suffix(own).is_some_and(|sub| sub.ends_with('.'));
        !own.is_empty() && (host == own || under)
    })
    .unwrap_or(true)
}

/// Runs `send`, where a redirect by the server takes the cookies of the site it goes to
/// along, as in a browser; also whether any of those were out of the scripts' reach.
pub async fn following<F: Future>(send: F) -> (F::Output, bool) {
    let send = async { (send.await, FOREIGN.with(Cell::get)) };
    FOREIGN.scope(Cell::new(false), send).await
}

/// One cookie as the manager lists it.
#[derive(Clone)]
pub struct Row {
    pub domain: String,
    pub path: String,
    pub name: String,
    pub value: String,
    /// `None` for a session cookie.
    pub expires: Option<String>,
    /// HttpOnly, Secure and SameSite, those set.
    pub flags: String,
}

fn row(c: &cookie_store::Cookie) -> Row {
    let flags = [
        c.http_only()
            .unwrap_or(false)
            .then(|| "HttpOnly".to_owned()),
        c.secure().unwrap_or(false).then(|| "Secure".to_owned()),
        c.same_site().map(|s| format!("SameSite={s}")),
    ];
    Row {
        domain: String::from(&c.domain),
        path: String::from(&c.path),
        name: c.name().to_owned(),
        value: c.value().to_owned(),
        expires: match &c.expires {
            cookie_store::CookieExpiration::AtUtc(t) => Some(format!(
                "{} {:02}:{:02} UTC",
                t.date(),
                t.hour(),
                t.minute()
            )),
            cookie_store::CookieExpiration::SessionEnd => None,
        },
        flags: flags.into_iter().flatten().collect::<Vec<_>>().join(", "),
    }
}

/// The cookies a response from `url` sets, in header order, as the jar keeps them: no
/// Domain is the host, no Path the URL's directory, Max-Age a time like Expires. Ones the
/// jar turns down (another site's domain) are left out.
pub fn from_response(headers: &[(String, String)], url: &Url) -> Vec<Row> {
    let set = headers
        .iter()
        .filter(|(k, _)| k.eq_ignore_ascii_case("set-cookie"));
    set.filter_map(|(_, v)| cookie_store::Cookie::parse(v.as_str(), url).ok())
        .map(|c| row(&c))
        .collect()
}

impl Jar {
    fn read(&self) -> RwLockReadGuard<'_, CookieStore> {
        self.0.read().unwrap_or_else(|e| e.into_inner())
    }

    fn write(&self) -> RwLockWriteGuard<'_, CookieStore> {
        self.0.write().unwrap_or_else(|e| e.into_inner())
    }

    /// Missing or unreadable JSON is an empty jar: cookies are a cache the server refills.
    /// Expired cookies are left out, so the next save stops carrying them.
    pub fn from_json(json: &str) -> Self {
        let store = cookie_store::serde::json::load(json.as_bytes()).unwrap_or_default();
        Self(RwLock::new(store))
    }

    /// In place of what's in the jar, which the clients hold: a sync merged it.
    pub fn reload(&self, json: &str) {
        *self.write() = Self::from_json(json)
            .0
            .into_inner()
            .unwrap_or_else(|e| e.into_inner());
    }

    /// Session cookies are kept too: in an API client, "logged in" should survive a restart.
    pub fn to_json(&self) -> Result<String, String> {
        let mut out = Vec::new();
        cookie_store::serde::json::save_incl_expired_and_nonpersistent(&self.read(), &mut out)
            .map_err(|e| format!("cookies: {e}"))?;
        String::from_utf8(out).map_err(|e| format!("cookies: {e}"))
    }

    /// Unexpired cookies, by domain then name.
    pub fn rows(&self) -> Vec<Row> {
        let store = self.read();
        let mut rows: Vec<Row> = store.iter_unexpired().map(row).collect();
        rows.sort_by(|a, b| (&a.domain, &a.name).cmp(&(&b.domain, &b.name)));
        rows
    }

    /// What a request to `url` would send, as (name, value).
    pub fn for_url(&self, url: &Url) -> Vec<(String, String)> {
        (self.read().matches(url).into_iter())
            .filter(|c| within_reach(c))
            .map(|c| (c.name().to_owned(), c.value().to_owned()))
            .collect()
    }

    /// As if `url` had answered `Set-Cookie: name=value` (a session cookie for its host).
    pub fn set(&self, url: &Url, name: &str, value: &str) -> Result<(), String> {
        let cookie = RawCookie::parse(format!("{name}={value}"))
            .map_err(|e| format!("cookie {name}: {e}"))?;
        let own =
            |own: &Option<Url>| (own.as_ref()).is_some_and(|o| o.host_str() == url.host_str());
        if !OWN.try_with(own).unwrap_or(true) {
            return Err(format!("cookie {name}: {url} isn't the request's own site"));
        }
        (self.write().insert_raw(&cookie, url))
            .map(drop)
            .map_err(|e| format!("cookie {name}: {e}"))
    }

    /// Removes the cookies named `name` (all of them: None) that `url` would be sent.
    pub fn unset(&self, url: &Url, name: Option<&str>) {
        let mut store = self.write();
        let doomed: Vec<(String, String, String)> = (store.matches(url).into_iter())
            .filter(|c| within_reach(c) && name.is_none_or(|n| c.name() == n))
            .map(|c| {
                (
                    String::from(&c.domain),
                    String::from(&c.path),
                    c.name().to_owned(),
                )
            })
            .collect();
        for (domain, path, name) in doomed {
            store.remove(&domain, &path, &name);
        }
    }

    /// A jar of its own holding what this one does now.
    pub fn copy(&self) -> Self {
        Self(RwLock::new(self.read().clone()))
    }

    /// Each of `other`'s cookies in place of this jar's with the same domain, path and
    /// name (an expired one expires it); the others stay.
    pub fn store_all(&self, other: &Jar) {
        let mut store = self.write();
        let all: Vec<_> = (store.iter_any().chain(other.read().iter_any()))
            .cloned()
            .collect();
        *store =
            CookieStore::from_cookies(all.into_iter().map(Ok::<_, ()>), true).unwrap_or_default();
    }

    pub fn remove(&self, row: &Row) {
        self.write().remove(&row.domain, &row.path, &row.name);
    }

    pub fn clear(&self) {
        self.write().clear();
    }
}

impl reqwest::cookie::CookieStore for Jar {
    fn set_cookies(&self, headers: &mut dyn Iterator<Item = &HeaderValue>, url: &Url) {
        let cookies = headers
            .filter_map(|v| v.to_str().ok())
            .filter_map(|s| RawCookie::parse(s.to_owned()).ok());
        self.write().store_response_cookies(cookies, url);
    }

    fn cookies(&self, url: &Url) -> Option<HeaderValue> {
        let store = self.read();
        let all = store.matches(url);
        let redirected = FOREIGN.try_with(|foreign| {
            let mut hops = 0;
            crate::http::trace(|t| hops = t.hops.len());
            foreign.set(foreign.get() || hops > 0 && all.iter().any(|c| !within_reach(c)));
            hops > 0
        });
        let redirected = redirected.unwrap_or(false);
        let pairs: Vec<String> = (all.into_iter())
            .filter(|c| redirected || within_reach(c))
            .map(|c| format!("{}={}", c.name(), c.value()))
            .collect();
        if pairs.is_empty() {
            return None;
        }
        let value = pairs.join("; ");
        // The first hop's, for the Timeline.
        crate::http::trace(|t| {
            t.cookie.get_or_insert_with(|| value.clone());
        });
        HeaderValue::from_str(&value).ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Whose answer a script may read: its own host's and what is under it, not its
    /// parent's (`someone.pages.test` is anybody) nor one that only looks alike.
    #[tokio::test]
    async fn regression_fb20261231b_a_site_is_its_host_and_what_is_under_it() {
        let own = |own: &str, url: &'static str| {
            let own = Url::parse(own).ok();
            async move { OWN.scope(own, async { own_site(url) }).await }
        };
        assert!(own("https://a.test/x", "http://a.test:8080/y").await);
        assert!(own("https://a.test/", "https://www.a.test/").await);
        for other in [
            "https://test/",
            "https://b.a.test.evil.test/",
            "https://nota.test/",
            "https://evil.test/a.test",
        ] {
            assert!(!own("https://a.test/", other).await, "{other}");
        }
        assert!(!own("not a url", "https://a.test/").await);
        assert!(own_site("https://a.test/"), "no script, no limit");
    }

    #[test]
    fn expired_cookies_are_not_carried_forever() {
        let url = Url::parse("https://example.com/").unwrap();
        let jar = Jar::default();
        let headers = [
            // 1 Jan is a Monday in both years, so the date stays valid after the move below.
            HeaderValue::from_static("old=1; Expires=Mon, 01 Jan 2035 00:00:00 GMT"),
            HeaderValue::from_static("session=2"),
        ];
        reqwest::cookie::CookieStore::set_cookies(&jar, &mut headers.iter(), &url);
        // Time passes: the saved expiry moves into the past.
        let saved = jar.to_json().unwrap().replace("2035", "2001");
        assert!(saved.contains("old=1"));
        let next = Jar::from_json(&saved).to_json().unwrap();
        assert!(!next.contains("old=1"), "{next}");
        assert!(
            next.contains("session=2"),
            "a session cookie survives a restart"
        );
    }
}
