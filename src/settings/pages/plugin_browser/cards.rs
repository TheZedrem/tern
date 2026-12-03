//! One plugin of one registry as the browser lists it (spec 0024, flow
//! 3), with the one button its state offers.

use super::*;

impl PluginBrowser {
    /// One plugin of one registry (flow 3).
    #[allow(clippy::too_many_arguments)]
    pub(super) fn card(
        &self,
        ix: usize,
        source: &Source,
        index_name: &str,
        plugin: &Listed,
        installed: &HashMap<String, String>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let offered = plugin.offered(Os::current(), plugins::API);
        let mut from = source.label.clone();
        if !source.official && !index_name.is_empty() {
            from = format!("{from} · {index_name}");
        }
        let mut about = div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .gap(px(2.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(
                        div()
                            .text_base()
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .child(plugin.name.clone()),
                    )
                    .children(offered.ok().map(|offered| {
                        div()
                            .text_xs()
                            .text_color(muted)
                            .child(format!("v{}", offered.version))
                    })),
            )
            .child(
                div()
                    .text_sm()
                    .whitespace_normal()
                    .child(plugin.description.clone()),
            );
        let by = match plugin.author.is_empty() {
            true => format!("From {from}"),
            false => format!("By {} · from {from}", plugin.author),
        };
        about = about.child(div().text_xs().text_color(muted).child(by));
        let control: AnyElement = match offered {
            Err(why) => div()
                .text_sm()
                .text_color(muted)
                .child(why.reason(Os::current()))
                .into_any_element(),
            Ok(offered) => self.control(ix, source, plugin, offered, installed, cx),
        };
        boxed(cx)
            .flex_row()
            .items_center()
            .when(offered.is_err(), |card| card.opacity(0.6))
            .child(about)
            .child(div().flex_shrink_0().child(control))
            .into_any_element()
    }

    /// An entry's one button, or what stands in its place.
    fn control(
        &self,
        ix: usize,
        source: &Source,
        plugin: &Listed,
        offered: &Offered,
        installed: &HashMap<String, String>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let said = |text: String| {
            div()
                .text_sm()
                .text_color(muted)
                .child(text)
                .into_any_element()
        };
        let [install, update] = [Target::Install, Target::Update].map(|target| {
            let (base, listed, version) = (source.base.clone(), plugin.clone(), offered.clone());
            cx.listener(move |this, _: &gpui::ClickEvent, window, cx| {
                this.install(&base, &listed, &version, target, window, cx);
            })
        });
        match self.offer(source, plugin, offered, installed) {
            Offer::Install => Button::new(("plugin-install", ix))
                .label("Install")
                .small()
                .primary()
                .on_click(install)
                .into_any_element(),
            Offer::Update => Button::new(("plugin-update", ix))
                .label(format!("Update to {}", offered.version))
                .small()
                .primary()
                .on_click(update)
                .into_any_element(),
            Offer::Waiting => said("Restart to update".to_owned()),
            Offer::Installed => said("Installed".to_owned()),
            Offer::Replace { from } => {
                let (base, listed, version) =
                    (source.base.clone(), plugin.clone(), offered.clone());
                Button::new(("plugin-replace", ix))
                    .label("Replace")
                    .small()
                    .outline()
                    .on_click(cx.listener(move |this, _, window, cx| {
                        let (base, listed) = (base.clone(), listed.clone());
                        this.confirm_replace(
                            base,
                            listed,
                            version.clone(),
                            from.clone(),
                            window,
                            cx,
                        );
                    }))
                    .into_any_element()
            }
            Offer::Downloading(done) => {
                let id = plugin.id.clone();
                let percent = done.saturating_mul(100) / offered.size.max(1);
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .child(div().text_sm().child(format!("Downloading… {percent}%")))
                    .child(
                        Button::new(("plugin-cancel", ix))
                            .label("Cancel")
                            .xsmall()
                            .ghost()
                            .on_click(cx.listener(move |this, _, _, _| {
                                if let Some(transfer) = this.transfers.get(&id) {
                                    transfer.cancelled.store(true, Ordering::Relaxed);
                                }
                            })),
                    )
                    .into_any_element()
            }
        }
    }
}
