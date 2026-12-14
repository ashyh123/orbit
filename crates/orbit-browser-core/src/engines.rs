//! Pure engine-routing rules: Chromium by default, or WebKit for DRM
//! streaming sites and their sign-in flows.

/// Which rendering engine a tab's URL belongs in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PageEngine {
    Chromium,
    WebKit,
}

/// The sites that open in WebKit: streaming services whose video is under
/// DRM. A site is its name and every name under it.
const STREAMING_SITES: &[&str] = &[
    "netflix.com",
    "disneyplus.com",
    "max.com",
    "hbomax.com",
    "primevideo.com",
    "hulu.com",
    "tv.apple.com",
    "music.apple.com",
    "open.spotify.com",
    "paramountplus.com",
    "peacocktv.com",
    "discoveryplus.com",
    "skyshowtime.com",
    "crunchyroll.com",
    "dazn.com",
    "viaplay.com",
    "viaplay.se",
    "tv4play.se",
];

/// Amazon's own shops, where Prime Video is under [`AMAZON_VIDEO`]. Only
/// that part of them is streaming: the rest is a shop like any other.
const AMAZON_SHOPS: &[&str] = &[
    "com", "co.uk", "de", "se", "fr", "it", "es", "nl", "pl", "ca", "com.au", "co.jp", "in",
    "com.br", "com.mx", "com.be", "com.tr", "ae", "sa", "sg",
];
/// Where Prime Video is in an Amazon shop.
const AMAZON_VIDEO: &str = "/gp/video";
/// Where an Amazon shop signs people in, Prime Video's people too.
const AMAZON_SIGN_IN: &str = "/ap/";

/// The sites a sign-in goes through on its way back to a streaming one:
/// accounts of the services themselves, and the big "Continue with" ones. A
/// site is its name and every name under it.
const SIGN_IN_SITES: &[&str] = &[
    "accounts.spotify.com",
    "challenge.spotify.com",
    "accounts.google.com",
    "accounts.youtube.com",
    "appleid.apple.com",
    "idmsa.apple.com",
    "account.apple.com",
];
/// The names a streaming service gives its sign-in pages, under its own
/// domain: `login.`, `auth.`, `accounts.` and the like.
const SIGN_IN_NAMES: &[&str] = &[
    "login", "auth", "account", "accounts", "signin", "sso", "id",
];
/// Facebook's own name, and where on it its sign-in and "Continue with
/// Facebook" pages are. The rest of Facebook is a site of its own.
const FACEBOOK: &str = "facebook.com";
const FACEBOOK_SIGN_IN: &[&str] = &[
    "/login",
    "/login.php",
    "/dialog/",
    "/checkpoint",
    "/two_step_verification",
];

/// The name of the machine in an address, in lower case (`www.netflix.com`),
/// and the path after it, without the query: `/browse`.
fn parts_of(url: &str) -> Option<(String, &str)> {
    let (scheme, rest) = url.split_once("://")?;
    if !scheme.eq_ignore_ascii_case("https") && !scheme.eq_ignore_ascii_case("http") {
        return None;
    }
    let end = rest.find(['/', '?', '#', '\\']).unwrap_or(rest.len());
    let (authority, after) = rest.split_at(end);
    let path = after.split(['?', '#']).next().unwrap_or("");
    let name = authority.rsplit('@').next()?;
    let name = match name.rsplit_once(':') {
        Some((name, port)) if port.bytes().all(|byte| byte.is_ascii_digit()) => name,
        _ => name,
    };
    (!name.is_empty()).then(|| (name.to_ascii_lowercase(), path))
}

/// Whether `host` is `site` or a name under it.
fn is_under(host: &str, site: &str) -> bool {
    host == site
        || host
            .strip_suffix(site)
            .is_some_and(|under| under.ends_with('.'))
}

/// Whether `path` is `prefix`, or goes on from it into a deeper part.
fn path_is_in(path: &str, prefix: &str) -> bool {
    path.strip_prefix(prefix)
        .is_some_and(|rest| prefix.ends_with('/') || rest.is_empty() || rest.starts_with('/'))
}

/// Whether `host` is one of Amazon's shops: `amazon.de`, `www.amazon.co.uk`.
fn is_amazon_shop(host: &str) -> bool {
    let name = host.strip_prefix("www.").unwrap_or(host);
    name.strip_prefix("amazon.")
        .is_some_and(|ending| AMAZON_SHOPS.contains(&ending))
}

/// The domain a streaming site is under, where its own sign-in pages are:
/// `spotify.com` for `open.spotify.com`.
fn domain_of(site: &str) -> &str {
    let mut dots = site.rmatch_indices('.');
    dots.next();
    match dots.next() {
        Some((dot, _)) => &site[dot + 1..],
        None => site,
    }
}

fn is_streaming(host: &str, path: &str) -> bool {
    STREAMING_SITES.iter().any(|site| is_under(host, site))
        || (is_amazon_shop(host) && path_is_in(path, AMAZON_VIDEO))
}

/// Whether an address is somewhere a sign-in to a streaming site goes.
fn is_sign_in(host: &str, path: &str) -> bool {
    let own = || {
        STREAMING_SITES.iter().any(|site| {
            let domain = domain_of(site);
            SIGN_IN_NAMES
                .iter()
                .any(|name| is_under(host, &format!("{name}.{domain}")))
        })
    };
    let facebook = || {
        is_under(host, FACEBOOK)
            && (FACEBOOK_SIGN_IN
                .iter()
                .any(|prefix| path_is_in(path, prefix))
                || is_versioned_facebook_dialog(path))
    };
    SIGN_IN_SITES.iter().any(|site| is_under(host, site))
        || (is_amazon_shop(host) && path_is_in(path, AMAZON_SIGN_IN))
        || own()
        || facebook()
}

/// Facebook's sign-in dialog for other sites also comes with a version in
/// front: `/v19.0/dialog/oauth`.
fn is_versioned_facebook_dialog(path: &str) -> bool {
    let mut parts = path.trim_start_matches('/').split('/');
    let version = parts.next().unwrap_or("");
    version.starts_with('v')
        && version[1..]
            .bytes()
            .all(|byte| byte.is_ascii_digit() || byte == b'.')
        && version.len() > 1
        && parts.next() == Some("dialog")
}

/// The engine an address is shown in, or `None` for one that says nothing
/// about it: an empty one, `about:blank`, or a page of the browser's own.
pub fn engine_for(url: &str) -> Option<PageEngine> {
    let (host, path) = parts_of(url)?;
    Some(if is_streaming(&host, path) {
        PageEngine::WebKit
    } else {
        PageEngine::Chromium
    })
}

/// The engine a page that is in `has` belongs in once it is at `url`. Like
/// [`engine_for`], except that a page in WebKit stays there for a sign-in.
pub fn engine_after(url: &str, has: PageEngine) -> Option<PageEngine> {
    let (host, path) = parts_of(url)?;
    let stays = has == PageEngine::WebKit && is_sign_in(&host, path);
    Some(if is_streaming(&host, path) || stays {
        PageEngine::WebKit
    } else {
        PageEngine::Chromium
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn streaming_sites_open_in_webkit_and_the_rest_in_chromium() {
        for url in [
            "https://www.netflix.com/browse",
            "https://netflix.com/",
            "HTTPS://WWW.NETFLIX.COM/watch/1?t=2",
            "https://www.disneyplus.com/home",
            "https://play.max.com/",
            "https://open.spotify.com/track/abc",
            "https://tv.apple.com/",
            "https://www.netflix.com:443/",
            "https://music.apple.com/se/album/1",
            "https://www.amazon.com/gp/video/detail/B0ABC",
            "https://amazon.co.uk/gp/video/storefront?ref=x",
            "https://www.amazon.de/gp/video",
        ] {
            assert_eq!(engine_for(url), Some(PageEngine::WebKit), "{url}");
        }
        for url in [
            "https://www.google.com/search?q=netflix.com",
            "https://example.com/netflix.com",
            // A name that only ends the same is another site.
            "https://notnetflix.com/",
            "https://netflix.com.example.org/",
            // Only its player is Spotify's protected one.
            "https://www.spotify.com/",
            "https://apple.com/",
            // Amazon is a shop, apart from its Prime Video.
            "https://www.amazon.com/",
            "https://www.amazon.com/dp/B0ABC",
            "https://www.amazon.com/gp/videogames",
            "https://www.amazon.com/s?k=/gp/video",
            "https://www.amazon.evil.com/gp/video",
            // A sign-in page opened by itself is a page like any other.
            "https://accounts.google.com/",
        ] {
            assert_eq!(engine_for(url), Some(PageEngine::Chromium), "{url}");
        }
    }

    #[test]
    fn an_address_that_is_no_site_asks_for_no_engine() {
        for url in ["", "about:blank", "sedna://settings", "file:///tmp/a.html"] {
            assert_eq!(engine_for(url), None, "{url}");
        }
        assert_eq!(
            parts_of("https://user@Example.com:8080/a?b=/c"),
            Some(("example.com".into(), "/a"))
        );
        assert_eq!(
            parts_of("https://example.com"),
            Some(("example.com".into(), ""))
        );
    }

    #[test]
    fn a_streaming_tab_stays_in_webkit_while_it_signs_in() {
        for url in [
            "https://accounts.spotify.com/en/login?continue=https%3A%2F%2Fopen.spotify.com",
            "https://challenge.spotify.com/c/abc",
            "https://accounts.google.com/o/oauth2/v2/auth?client_id=1",
            "https://accounts.youtube.com/accounts/SetSID",
            "https://appleid.apple.com/auth/authorize",
            "https://idmsa.apple.com/appleauth/auth/signin",
            "https://www.facebook.com/login.php?skip_api_login=1",
            "https://www.facebook.com/login/device-based/regular/login/",
            "https://www.facebook.com/dialog/oauth?client_id=1",
            "https://www.facebook.com/v19.0/dialog/oauth?client_id=1",
            "https://m.facebook.com/checkpoint/",
            "https://auth.hulu.com/web/login",
            "https://login.disneyplus.com/",
            "https://www.amazon.com/ap/signin?openid.return_to=x",
            "https://www.amazon.co.uk/ap/mfa",
            // Still streaming, as it was.
            "https://www.netflix.com/login",
        ] {
            assert_eq!(
                engine_after(url, PageEngine::WebKit),
                Some(PageEngine::WebKit),
                "{url}"
            );
            // Where the page is in Chromium, signing in leaves it there.
            if engine_for(url) == Some(PageEngine::Chromium) {
                assert_eq!(
                    engine_after(url, PageEngine::Chromium),
                    Some(PageEngine::Chromium),
                    "{url}"
                );
            }
        }
    }

    #[test]
    fn a_streaming_tab_leaves_webkit_for_any_other_site() {
        for url in [
            "https://www.google.com/search?q=netflix",
            "https://mail.google.com/",
            "https://www.facebook.com/",
            "https://www.facebook.com/loginfo",
            "https://www.facebook.com/someone/posts/1",
            "https://www.facebook.com/vacation/dialog",
            "https://www.amazon.com/dp/B0ABC",
            "https://accounts.google.com.evil.example/",
            "https://login.example.com/",
            "https://www.apple.com/",
        ] {
            assert_eq!(
                engine_after(url, PageEngine::WebKit),
                Some(PageEngine::Chromium),
                "{url}"
            );
        }
        assert_eq!(engine_after("about:blank", PageEngine::WebKit), None);
    }

    #[test]
    fn a_streaming_site_is_under_its_own_domain() {
        assert_eq!(domain_of("open.spotify.com"), "spotify.com");
        assert_eq!(domain_of("netflix.com"), "netflix.com");
        assert_eq!(domain_of("tv.apple.com"), "apple.com");
    }
}
