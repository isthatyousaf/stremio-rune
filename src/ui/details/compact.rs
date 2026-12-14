//! Stacked Details layout for the Web client's 800px breakpoint.
use super::{MetaItem, State, Ui, Video, button, scroll};
use rune::{Align, El, SurfaceFit, TextStyle, col, el};
use url::Url;

impl Ui<'_> {
    pub(super) fn compact_details(
        &self,
        root: El,
        header: El,
        item: &MetaItem,
        video: Option<&Video>,
        panel: El,
    ) -> El {
        let u = self.u;
        let m = &item.preview;
        let hidden =
            self.m.ctx.profile.settings.hide_spoilers && video.is_some_and(|v| !self.watched(v));
        let mut overview = col().w_full().items_center().px(1.25 * u).pt(0.875 * u);
        if let Some(video) = video {
            overview = overview.child(self.episode_facts(video, m, true));
        } else {
            overview = overview.child(self.facts(m, false).gap(1.75 * u).center());
        }
        if let Some(description) = video
            .filter(|_| !hidden)
            .and_then(|v| v.overview.as_deref())
            .or(m.description.as_deref())
        {
            let mut text = self
                .paragraph(description, 0.875, 1.53125)
                .key("description")
                .align(Align::Center)
                .color(self.c.muted)
                .mt(0.875 * u);
            if !self.s.description_expanded {
                text = text.max_lines(2);
            }
            overview = overview.child(text);
        }
        if item.is_live() {
            overview = overview.child(self.broadcasts(item));
        }
        if video.is_none() {
            if self.s.description_expanded {
                overview = overview.child(self.meta_links(m).mt(u));
            }
            let label = if self.s.description_expanded {
                "Show Less"
            } else {
                "Show More"
            };
            overview = overview.child(
                button(self.tr(label))
                    .key("expand-details")
                    .mt(0.75 * u)
                    .h(1.75 * u)
                    .px(u)
                    .child(self.label(label, 0.9375, 700.).color(self.c.accent))
                    .on_press(|s: &mut State| s.description_expanded ^= true),
            );
        }
        if let Some(resume) = self.resume_button(m, video) {
            overview = overview.child(resume.mt(u));
        }
        overview = overview
            .child(self.detail_actions(m).mt(1.75 * u))
            .child(el().h(u));

        // The list has its own scroll region. Allow the outer scroll to bring
        // the entire region into view below the persistent navigation controls.
        let height = (self.h - self.bar_height() - 4.5 * u).max(12. * u);
        let list = col()
            .key("details-panel")
            .w_full()
            .h(height)
            .px(0.75 * u)
            .child(panel);
        let content = scroll("details-scroll")
            .w_full()
            .h_full()
            .child(self.compact_cover(item, video, hidden))
            .child(overview)
            .child(list)
            .child(el().h(4.5 * u));
        root.child(content).child(header.absolute(0., 0.)).child(
            self.library_toggles(m)
                .absolute(1.25 * u, self.h - 4.5 * u)
                .fill(self.c.gradient),
        )
    }

    fn compact_cover(&self, item: &MetaItem, video: Option<&Video>, hidden: bool) -> El {
        let (u, m) = (self.u, &item.preview);
        let h = (self.h * 0.7).min(self.w * 4. / 3.);
        // Match object-position 50% 25% while preserving the source aspect ratio.
        let artwork = |url: Option<&Url>| {
            let height = url
                .and_then(|url| self.s.art.logo(url))
                .map_or(h, |bounds| {
                    let (width, height) = bounds.source;
                    (self.w * height as f32 / width as f32).max(h)
                });
            self.s
                .art
                .picture(url, SurfaceFit::Fill)
                .absolute(0., (h - height) * 0.25)
                .size(self.w, height)
        };
        let mut art = el()
            .absolute(0., 0.)
            .size(self.w, h)
            .clip_soft(0.)
            .child(artwork(m.background.as_ref()));
        if let Some(image) = video
            .filter(|_| !hidden)
            .and_then(|v| v.thumbnail.as_ref())
            .and_then(|t| Url::parse(t).ok())
        {
            art = art.child(artwork(Some(&image)));
        }
        let bg = self.c.bg;
        // Fold the cover's opacity mask into the scrim. Use the page's
        // mid-tone at the edge so the artwork fades into the title panel.
        let edge = bg.mix(self.c.gradient, 0.4);
        let art = art
            .child(el().absolute(0., 0.).size(self.w, h).linear_gradient(
                0.,
                [
                    (0., edge),
                    (0.14, edge.alpha(0.86)),
                    (0.26, bg.alpha(0.65)),
                    (0.34, bg.alpha(0.47)),
                    (0.48, bg.alpha(0.09)),
                    (0.56, bg.alpha(0.)),
                    (1., bg.alpha(0.45)),
                ],
            ))
            .child(
                el().absolute(0., 0.)
                    .size(self.w, self.bar_height() + 1.5 * u)
                    .linear_gradient(
                        std::f32::consts::PI,
                        [
                            (0., bg.alpha(0.70)),
                            (0.45, bg.alpha(0.35)),
                            (1., bg.alpha(0.)),
                        ],
                    ),
            );
        let cover = col()
            .key("details-cover")
            .w_full()
            .h(h)
            .child(art)
            .child(el().grow(1.));
        let mut copy = col().w_full().items_center().px(1.25 * u).pb(0.625 * u);
        if let Some(video) = video {
            let context = match &video.series_info {
                Some(info) => format!(
                    "{} · {} {} · {} {}",
                    m.name,
                    self.tr("Season"),
                    info.season,
                    self.tr("Episode"),
                    info.episode
                ),
                None => m.name.clone(),
            };
            let title = if hidden {
                self.tr("Episode")
            } else {
                &video.title
            };
            copy = copy
                .child(
                    self.txt(context.to_uppercase(), 0.8125, 700.)
                        .color(self.c.muted)
                        .max_w(self.w - 2.5 * u)
                        .truncate(),
                )
                .child(
                    self.txt(title, 2., 600.)
                        .font(TextStyle::new(2. * u, 600.).lh(2.4 * u))
                        .w_full()
                        .align(Align::Center)
                        .wrap()
                        .max_lines(2)
                        .mt(0.5 * u),
                );
        } else {
            let logo_h = (0.16 * h).clamp(3. * u, 6. * u);
            copy = copy.child(self.title_art(m, (self.w * 0.65).min(24. * u), logo_h));
        }
        cover.child(copy)
    }
}
