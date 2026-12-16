//! Minecraft news for the News tab.
//!
//! Sources are Mojang's own feeds (the same ones the official launcher
//! reads), fetched in parallel with short timeouts so a slow/dead
//! endpoint can never hang the tab:
//! - `launchercontent.mojang.com/news.json` - general news articles
//!   (title / text / date / readMoreLink, filtered to Java-flavoured
//!   entries when the feed says what it is about);
//! - `launchercontent.mojang.com/javaPatchNotes.json` - Java patch
//!   notes ("what's new in this snapshot/release"), HTML body stripped
//!   to a plain-text snippet;
//! - `minecraft.net/en-us/feeds/community-content/rss` - the current
//!   minecraft.net RSS (parsed with plain string surgery: titles,
//!   links, descriptions and dates, no XML crate needed).
//!
//! Whatever fails is skipped; the caller falls back to the newest
//! versions from the Mojang manifest when nothing came back at all.

use serde::Deserialize;
use std::time::Duration;

#[derive(Clone, Debug, Default)]
pub struct MinecraftNewsEntry {
    pub title: String,
    pub text: String,
    pub date: String,
    pub link: String,
    pub category: String,
    /// Absolute illustration URL (Mojang's launchercontent images).
    /// Empty when the source feed carries no image (RSS, manifest
    /// fallback cards).
    pub image_url: String,
}

const NEWS_URL: &str = "https://launchercontent.mojang.com/news.json";
const PATCH_NOTES_URL: &str = "https://launchercontent.mojang.com/javaPatchNotes.json";
const RSS_URL: &str = "https://www.minecraft.net/en-us/feeds/community-content/rss";

#[derive(Deserialize, Default)]
struct NewsFeed {
    #[serde(default)]
    entries: Vec<RawEntry>,
}

#[derive(Deserialize, Default)]
struct RawEntry {
    #[serde(default)]
    title: String,
    #[serde(default)]
    text: String,
    #[serde(default)]
    date: String,
    #[serde(default)]
    category: String,
    #[serde(default, rename = "readMoreLink")]
    read_more_link: String,
    #[serde(default, rename = "newsType")]
    news_type: Vec<String>,
    #[serde(default)]
    body: String,
    #[serde(default, rename = "type")]
    kind: String,
    /// Patch-note banner (`{"url": "/images/...", "title": ...}`).
    #[serde(default)]
    image: Option<RawImage>,
    /// News-article banner (772x350), preferred over `image`.
    #[serde(default, rename = "newsPageImage")]
    news_page_image: Option<RawImage>,
    #[serde(default, rename = "playPageImage")]
    play_page_image: Option<RawImage>,
}

#[derive(Deserialize, Default)]
struct RawImage {
    #[serde(default)]
    url: String,
}

/// Mojang feeds ship image URLs relative to launchercontent
/// (`/images/...jpeg`); make them absolute, pass absolute URLs
/// through, drop anything else.
fn resolve_image_url(url: &str) -> String {
    let url = url.trim();
    if url.is_empty() {
        return String::new();
    }
    if url.starts_with("https://") || url.starts_with("http://") {
        return url.to_string();
    }
    if let Some(rest) = url.strip_prefix('/') {
        return format!("https://launchercontent.mojang.com/{}", rest);
    }
    format!("https://launchercontent.mojang.com/{}", url)
}

fn entry_image_url(e: &RawEntry) -> String {
    for img in [&e.news_page_image, &e.play_page_image, &e.image] {
        if let Some(img) = img {
            let resolved = resolve_image_url(&img.url);
            if !resolved.is_empty() {
                return resolved;
            }
        }
    }
    String::new()
}

/// Strip HTML tags and the few entities Mojang's bodies actually use,
/// collapse whitespace, so a patch-note body reads fine as a label.
fn strip_html(html: &str) -> String {
    let mut out = String::with_capacity(html.len());
    let mut in_tag = false;
    for ch in html.chars() {
        match ch {
            '<' => in_tag = true,
            '>' => in_tag = false,
            _ if !in_tag => out.push(ch),
            _ => {}
        }
    }
    let out = out
        .replace("&nbsp;", " ")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&apos;", "'")
        .replace("&amp;", "&");
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// minecraft.net article slug for a patch-note title
/// ("Minecraft Snapshot 24w03b" -> "minecraft-snapshot-24w03b",
/// which is exactly how Mojang slugs those articles).
fn article_slug(title: &str) -> String {
    let mut slug = String::new();
    let mut last_dash = true; // also trims a leading separator
    for ch in title.chars() {
        if ch.is_ascii_alphanumeric() {
            slug.push(ch.to_ascii_lowercase());
            last_dash = false;
        } else if !last_dash {
            slug.push('-');
            last_dash = true;
        }
    }
    while slug.ends_with('-') {
        slug.pop();
    }
    slug
}

fn truncate_chars(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        let cut: String = s.chars().take(max).collect();
        format!("{}…", cut.trim_end())
    }
}

/// Extract the text inside `<tag>...</tag>` from an RSS chunk,
/// unwrapping CDATA if present.
fn rss_tag(chunk: &str, tag: &str) -> String {
    let open = format!("<{}>", tag);
    let Some(start) = chunk.find(&open) else {
        return String::new();
    };
    let rest = &chunk[start + open.len()..];
    let close = format!("</{}>", tag);
    let Some(end) = rest.find(&close) else {
        return String::new();
    };
    let raw = &rest[..end];
    let raw = raw
        .trim()
        .strip_prefix("<![CDATA[")
        .and_then(|r| r.strip_suffix("]]>"))
        .unwrap_or(raw)
        .trim();
    strip_html(raw)
}

fn parse_rss(xml: &str) -> Vec<MinecraftNewsEntry> {
    let mut out = Vec::new();
    for chunk in xml.split("<item>").skip(1) {
        let title = rss_tag(chunk, "title");
        if title.is_empty() {
            continue;
        }
        out.push(MinecraftNewsEntry {
            text: truncate_chars(&rss_tag(chunk, "description"), 300),
            date: rss_tag(chunk, "pubDate"),
            link: rss_tag(chunk, "link"),
            category: "minecraft.net".to_string(),
            // The minecraft.net RSS items carry no image tag at all.
            image_url: String::new(),
            title,
        });
    }
    out
}

fn parse_news_feed(feed: NewsFeed) -> Vec<MinecraftNewsEntry> {
    let mut out = Vec::new();
    for e in feed.entries {
        if e.title.trim().is_empty() {
            continue;
        }
        // Patch-note entries carry `body` (+version/type) instead of
        // the news `text`/`date`/`readMoreLink` fields.
        let is_patch_note = !e.body.trim().is_empty();
        if is_patch_note {
            out.push(MinecraftNewsEntry {
                text: truncate_chars(&strip_html(&e.body), 320),
                category: if e.kind.is_empty() {
                    "Java patch notes".to_string()
                } else {
                    format!("Java patch notes · {}", e.kind)
                },
                link: {
                    let slug = article_slug(&e.title);
                    if slug.is_empty() {
                        String::new()
                    } else {
                        format!("https://www.minecraft.net/en-us/article/{}", slug)
                    }
                },
                image_url: entry_image_url(&e),
                title: e.title,
                date: String::new(),
            });
            continue;
        }
        // Keep Java-relevant news when the feed labels the entry;
        // unlabelled entries are kept too (better than an empty tab).
        let java_labelled = e.news_type.iter().any(|t| t.eq_ignore_ascii_case("java"))
            || e.category.to_lowercase().contains("java");
        let labelled = !e.news_type.is_empty()
            || e.category.to_lowercase().contains("minecraft");
        if labelled && !java_labelled {
            continue;
        }
        out.push(MinecraftNewsEntry {
            image_url: entry_image_url(&e),
            title: e.title,
            text: e.text,
            date: e.date,
            link: e.read_more_link,
            category: if e.category.is_empty() {
                "Minecraft news".to_string()
            } else {
                e.category
            },
        });
    }
    out
}

/// Fetch Minecraft news from all Mojang sources in parallel.
/// Err only when every source failed to produce a single entry.
pub async fn fetch_minecraft_news() -> Result<Vec<MinecraftNewsEntry>, String> {
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
        .connect_timeout(Duration::from_secs(5))
        .user_agent("Void-Launcher (native Minecraft launcher)")
        .build()
        .unwrap_or_else(|_| reqwest::Client::new());

    async fn get_text(client: &reqwest::Client, url: &str) -> Result<String, String> {
        let resp = client
            .get(url)
            .send()
            .await
            .map_err(|e| e.to_string())?;
        if !resp.status().is_success() {
            return Err(format!("HTTP {}", resp.status()));
        }
        resp.text().await.map_err(|e| e.to_string())
    }

    let (news_res, patch_res, rss_res) = tokio::join!(
        get_text(&client, NEWS_URL),
        get_text(&client, PATCH_NOTES_URL),
        get_text(&client, RSS_URL),
    );

    let mut errors: Vec<String> = Vec::new();
    let mut out: Vec<MinecraftNewsEntry> = Vec::new();

    match news_res {
        Ok(text) => match serde_json::from_str::<NewsFeed>(&text) {
            Ok(feed) => out.extend(parse_news_feed(feed)),
            Err(e) => errors.push(format!("news.json: {e}")),
        },
        Err(e) => errors.push(format!("news.json: {e}")),
    }
    match patch_res {
        Ok(text) => match serde_json::from_str::<NewsFeed>(&text) {
            Ok(feed) => out.extend(parse_news_feed(feed)),
            Err(e) => errors.push(format!("javaPatchNotes.json: {e}")),
        },
        Err(e) => errors.push(format!("javaPatchNotes.json: {e}")),
    }
    match rss_res {
        Ok(xml) => out.extend(parse_rss(&xml)),
        Err(e) => errors.push(format!("minecraft.net RSS: {e}")),
    }

    // De-duplicate by title, then newest first (entries without a
    // date sink to the bottom, keeping their feed order).
    let mut seen: Vec<String> = Vec::new();
    out.retain(|e| {
        let key = e.title.trim().to_lowercase();
        if key.is_empty() || seen.contains(&key) {
            false
        } else {
            seen.push(key);
            true
        }
    });
    out.sort_by(|a, b| b.date.cmp(&a.date));

    if out.is_empty() {
        if errors.is_empty() {
            Err("Mojang news feeds returned no entries".to_string())
        } else {
            Err(errors.join("; "))
        }
    } else {
        Ok(out)
    }
}

#[cfg(test)]
mod news_parse_tests {
    use super::*;

    #[test]
    fn strip_html_removes_tags_and_entities() {
        assert_eq!(
            strip_html("<p>Hello <b>world</b> &amp; friends</p>"),
            "Hello world & friends"
        );
    }

    #[test]
    fn rss_items_are_extracted() {
        let xml = "<rss><channel><item><title><![CDATA[New Snapshot]]></title>\
            <link>https://www.minecraft.net/article/x</link>\
            <description><p>Stuff</p></description>\
            <pubDate>Mon, 01 Dec 2025 10:00:00 GMT</pubDate></item></channel></rss>";
        let items = parse_rss(xml);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].title, "New Snapshot");
        assert_eq!(items[0].text, "Stuff");
        assert_eq!(items[0].link, "https://www.minecraft.net/article/x");
    }

    #[test]
    fn patch_notes_use_body_text() {
        let feed: NewsFeed = serde_json::from_str(
            r#"{"entries":[{"title":"Minecraft Snapshot 24w03b","type":"snapshot","body":"<p>Fixes a crash.</p>"}]}"#,
        )
        .unwrap();
        let out = parse_news_feed(feed);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].text, "Fixes a crash.");
        assert_eq!(out[0].category, "Java patch notes · snapshot");
        assert_eq!(
            out[0].link,
            "https://www.minecraft.net/en-us/article/minecraft-snapshot-24w03b"
        );
    }

    #[test]
    fn relative_mojang_images_become_absolute() {
        assert_eq!(
            resolve_image_url("/images/abc-de_launcher.jpeg"),
            "https://launchercontent.mojang.com/images/abc-de_launcher.jpeg"
        );
        assert_eq!(
            resolve_image_url("https://example.com/x.png"),
            "https://example.com/x.png"
        );
        assert_eq!(resolve_image_url(""), "");
    }

    #[test]
    fn news_entries_prefer_news_page_image() {
        let feed: NewsFeed = serde_json::from_str(
            r#"{"entries":[{"title":"Some News","text":"Hello","playPageImage":{"url":"/images/play.jpg"},"newsPageImage":{"url":"/images/page.jpg"}}]}"#,
        )
        .unwrap();
        let out = parse_news_feed(feed);
        assert_eq!(out.len(), 1);
        assert_eq!(
            out[0].image_url,
            "https://launchercontent.mojang.com/images/page.jpg"
        );
    }
}
