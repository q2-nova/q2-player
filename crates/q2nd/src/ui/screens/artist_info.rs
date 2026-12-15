//! Scrollable artist biography and similar artists, backed by local SQLite
//! persistence (`offline_artists`) so artist info works offline too.
use crate::gfx::Rect;
use crate::library::{LibError, Policy};
use crate::ui::info_text::InfoText;
use crate::ui::{Action, Ctx, Draw, Event, Screen};

struct Loaded {
    result: Result<(String, Option<String>, Vec<subsonic::Artist>), LibError>,
}

pub struct ArtistInfoScreen {
    id: String,
    name: String,
    token: u64,
    loading: bool,
    biography: Option<String>,
    similar: Vec<subsonic::Artist>,
    error: Option<String>,
    text: InfoText,
}

impl ArtistInfoScreen {
    pub fn new(id: String, name: String) -> Self {
        Self {
            id,
            name,
            token: 0,
            loading: false,
            biography: None,
            similar: Vec::new(),
            error: None,
            text: InfoText::default(),
        }
    }

    fn load(&mut self, ctx: &mut Ctx, policy: Policy) {
        self.token = self.token.wrapping_add(1);
        self.loading = true;
        self.error = None;
        let id = self.id.clone();
        let name = self.name.clone();
        let lib = ctx.lib.clone();
        ctx.foreground_task(self.token, move |reply| async move {
            let result = lib.artist_info_async(id, name, policy).await;
            reply.send(Loaded { result });
        });
    }
}

/// Strips HTML tags (such as Last.fm `<a href=...>Read more on Last.fm</a>`)
/// and decodes common HTML entities for clean display on the Q2 screen.
pub(crate) fn clean_biography(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut in_tag = false;
    for ch in raw.chars() {
        match ch {
            '<' => in_tag = true,
            '>' => in_tag = false,
            _ if !in_tag => out.push(ch),
            _ => {}
        }
    }
    let decoded = out
        .replace("&amp;", "&")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&apos;", "'")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&nbsp;", " ");
    let trimmed = decoded.trim();
    // Strip trailing "Read more on Last.fm." boilerplate when present.
    trimmed
        .strip_suffix("Read more on Last.fm.")
        .or_else(|| trimmed.strip_suffix("Read more on Last.fm"))
        .unwrap_or(trimmed)
        .trim()
        .to_string()
}

impl Screen for ArtistInfoScreen {
    fn title(&self) -> String {
        format!("{} · Info", self.name)
    }

    fn script_ready(&self) -> bool {
        !self.loading
    }

    #[cfg(test)]
    fn audit(&self) -> crate::ui::hierarchy::Surface {
        let (scroll, lines) = self.text.audit();
        crate::ui::hierarchy::Surface::widget(
            "ArtistInfoScreen",
            format!("id={};loading={};error={};scroll={};lines={:?}", self.id, self.loading, self.error.is_some(), scroll, lines),
        )
        .contextual()
    }

    fn enter(&mut self, ctx: &mut Ctx) {
        if self.token == 0 {
            self.load(ctx, Policy::PreferCache);
        }
    }

    fn event(&mut self, event: Event, ctx: &mut Ctx) -> Action {
        match event {
            Event::Scroll(ticks) => {
                self.text.scroll_by(ticks);
                Action::Stay
            }
            Event::Center if !self.loading => {
                self.load(ctx, Policy::NetworkOnly);
                self.text.relayout();
                Action::Stay
            }
            _ => Action::None,
        }
    }

    fn loaded(&mut self, token: u64, data: Box<dyn std::any::Any + Send>, _ctx: &mut Ctx) {
        if token != self.token {
            return;
        }
        let Ok(data) = data.downcast::<Loaded>() else { return };
        self.loading = false;
        match data.result {
            Ok((name, bio, similar)) => {
                if !name.is_empty() {
                    self.name = name;
                }
                self.biography = bio.map(|b| clean_biography(&b)).filter(|b| !b.is_empty());
                self.similar = similar;
                self.error = None;
            }
            Err(_) => {
                self.error = Some("No local artist info saved yet. Connect to load artist details.".into());
            }
        }
        self.text.relayout();
    }

    fn draw(&mut self, d: &mut Draw, area: Rect) {
        let loading = self.loading;
        let name = self.name.clone();
        let bio = self.biography.clone();
        let similar = self.similar.clone();
        let error = self.error.clone();
        let footer = if loading { "Loading…" } else { "Wheel: Scroll  ·  Back: Return" };
        self.text.draw(d, area, footer, move || {
            let mut paragraphs = vec![(name, true)];
            if loading {
                paragraphs.push(("Loading artist info…".into(), false));
                return paragraphs;
            }
            if let Some(err) = error {
                paragraphs.push((err, false));
                return paragraphs;
            }
            match bio {
                Some(b) => paragraphs.push((b, false)),
                None => paragraphs.push(("No biography available for this artist.".into(), false)),
            }
            if !similar.is_empty() {
                paragraphs.push((String::new(), false));
                paragraphs.push(("Similar Artists".into(), true));
                let names: Vec<&str> = similar.iter().map(|a| a.name.as_str()).collect();
                paragraphs.push((names.join(", "), false));
            }
            paragraphs
        });
    }
}
