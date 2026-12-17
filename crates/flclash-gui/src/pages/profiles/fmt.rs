//! Formatting and painting helpers for the profiles page.
//!
//! Kept free of widget state so the date/interval/traffic logic can be unit
//! tested without a running egui context.

use eframe::egui::{self, Align2, Color32, FontId, Pos2, Rect, Ui};
use flclash_core::model::{Lang, ProfileType, SubscriptionInfo};

use crate::components;
use crate::i18n::tr;

// ---------------------------------------------------------------------------
// Time formatting
// ---------------------------------------------------------------------------

/// `YYYY-MM-DD HH:MM` in the local time zone.
pub fn format_datetime(secs: i64) -> String {
    match chrono::DateTime::<chrono::Utc>::from_timestamp(secs, 0) {
        Some(dt) => dt
            .with_timezone(&chrono::Local)
            .format("%Y-%m-%d %H:%M")
            .to_string(),
        None => "—".to_string(),
    }
}

/// `YYYY-MM-DD` in the local time zone.
pub fn format_date(secs: i64) -> String {
    match chrono::DateTime::<chrono::Utc>::from_timestamp(secs, 0) {
        Some(dt) => dt
            .with_timezone(&chrono::Local)
            .format("%Y-%m-%d")
            .to_string(),
        None => "—".to_string(),
    }
}

/// `HH:MM:SS` in the local time zone from unix milliseconds.
#[allow(dead_code)] // exercised by the unit tests below
pub fn format_clock_ms(ms: i64) -> String {
    match chrono::DateTime::<chrono::Utc>::from_timestamp_millis(ms) {
        Some(dt) => dt
            .with_timezone(&chrono::Local)
            .format("%H:%M:%S")
            .to_string(),
        None => "--:--:--".to_string(),
    }
}

/// Human friendly "last updated" text; falls back to an absolute timestamp
/// for updates older than a month.
pub fn format_updated(last_update: i64, now_secs: i64, lang: Lang) -> String {
    if last_update <= 0 {
        return tr(lang, "尚未更新", "Never updated").to_string();
    }
    let delta = now_secs.saturating_sub(last_update);
    if delta < 0 {
        return format_datetime(last_update);
    }
    let zh = matches!(lang, Lang::Zh);
    if delta < 60 {
        tr(lang, "刚刚更新", "Updated just now").to_string()
    } else if delta < 3600 {
        let mins = delta / 60;
        if zh {
            format!("{mins} 分钟前更新")
        } else {
            format!("Updated {mins} min ago")
        }
    } else if delta < 86_400 {
        let hours = delta / 3600;
        if zh {
            format!("{hours} 小时前更新")
        } else if hours == 1 {
            "Updated 1 hour ago".to_string()
        } else {
            format!("Updated {hours} hours ago")
        }
    } else if delta < 86_400 * 30 {
        let days = delta / 86_400;
        if zh {
            format!("{days} 天前更新")
        } else if days == 1 {
            "Updated 1 day ago".to_string()
        } else {
            format!("Updated {days} days ago")
        }
    } else {
        format_datetime(last_update)
    }
}

/// Auto-update interval text, e.g. "每 24 小时自动更新" / "Auto every 24 h".
pub fn format_auto_update(interval_ms: u64, lang: Lang) -> String {
    let zh = matches!(lang, Lang::Zh);
    let ms = interval_ms.max(1000);
    if ms < 60_000 {
        let secs = ms / 1000;
        if zh {
            format!("每 {secs} 秒自动更新")
        } else {
            format!("Auto every {secs} s")
        }
    } else if ms % 3_600_000 == 0 {
        let hours = ms / 3_600_000;
        if zh {
            format!("每 {hours} 小时自动更新")
        } else {
            format!("Auto every {hours} h")
        }
    } else if ms % 60_000 == 0 {
        let mins = ms / 60_000;
        if zh {
            format!("每 {mins} 分钟自动更新")
        } else {
            format!("Auto every {mins} min")
        }
    } else if ms % 1000 == 0 {
        let secs = ms / 1000;
        if zh {
            format!("每 {secs} 秒自动更新")
        } else {
            format!("Auto every {secs} s")
        }
    } else if zh {
        "自动更新".to_string()
    } else {
        "Auto-update".to_string()
    }
}

/// Compact relative timestamp used in the editor dialog meta row.
pub fn format_updated_short(last_update: i64, now_secs: i64, lang: Lang) -> String {
    if last_update <= 0 {
        return tr(lang, "尚未更新", "Never updated").to_string();
    }
    let delta = now_secs.saturating_sub(last_update);
    let zh = matches!(lang, Lang::Zh);
    if delta < 0 {
        return format_datetime(last_update);
    }
    if delta < 60 {
        tr(lang, "刚刚更新", "Updated just now").to_string()
    } else if delta < 3600 {
        let mins = delta / 60;
        if zh {
            format!("{mins} 分钟前更新")
        } else {
            format!("Updated {mins} min ago")
        }
    } else if delta < 86_400 {
        let hours = delta / 3600;
        if zh {
            format!("{hours} 小时前更新")
        } else {
            format!("Updated {hours} h ago")
        }
    } else {
        format_datetime(last_update)
    }
}

// ---------------------------------------------------------------------------
// Profile presentation
// ---------------------------------------------------------------------------

pub fn type_label(kind: ProfileType, lang: Lang) -> &'static str {
    match kind {
        ProfileType::Url => "URL",
        ProfileType::File => tr(lang, "文件", "File"),
        ProfileType::Custom => tr(lang, "自定义", "Custom"),
    }
}

pub fn type_icon(kind: ProfileType) -> &'static str {
    match kind {
        ProfileType::Url => egui_phosphor::regular::LINK,
        ProfileType::File => egui_phosphor::regular::FILE,
        ProfileType::Custom => egui_phosphor::regular::CODE,
    }
}

/// The second line description for non-URL profiles (URL profiles show their
/// actual link instead).
pub fn kind_description(kind: ProfileType, lang: Lang) -> &'static str {
    match kind {
        ProfileType::Url => "",
        ProfileType::File => tr(lang, "本地 YAML 配置文件", "Local YAML config file"),
        ProfileType::Custom => tr(lang, "自定义 YAML 配置", "Custom YAML config"),
    }
}

/// Fraction (`0..=1`) of the subscription quota consumed, or `None` when the
/// subscription reports no total (unlimited / unknown).
pub fn traffic_ratio(info: &SubscriptionInfo) -> Option<f32> {
    if info.total == 0 {
        return None;
    }
    let used = info.upload.saturating_add(info.download);
    Some((used as f64 / info.total as f64).clamp(0.0, 1.0) as f32)
}

pub fn traffic_used(info: &SubscriptionInfo) -> u64 {
    info.upload.saturating_add(info.download)
}

/// Height of the subscription inset block for a profile card. Matches the
/// vertical layout in `paint_subscription` (top pad 10 + row 16 + [gap 8 + bar 5
/// + gap 9] + row 16 + bottom pad 10).
pub fn subscription_height(info: &SubscriptionInfo) -> f32 {
    if info.total > 0 {
        74.0
    } else {
        60.0
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrafficTone {
    Normal,
    Warning,
    Danger,
}

pub fn traffic_tone(ratio: f32) -> TrafficTone {
    if ratio >= 1.0 {
        TrafficTone::Danger
    } else if ratio >= 0.85 {
        TrafficTone::Warning
    } else {
        TrafficTone::Normal
    }
}

pub fn traffic_percent_text(ratio: f32) -> String {
    format!("{:.0}%", (ratio * 100.0).round())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExpiryTone {
    Healthy,
    Soon,
    Expired,
    Never,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExpiryInfo {
    /// Left-aligned label, e.g. "有效期至 2027-01-01".
    pub text: String,
    /// Right-aligned pill text when there is an expiry date.
    pub remaining: Option<String>,
    pub tone: ExpiryTone,
}

/// Expiry presentation for a subscription: date, remaining time and urgency.
pub fn expiry_info(info: &SubscriptionInfo, now_secs: i64, lang: Lang) -> ExpiryInfo {
    let zh = matches!(lang, Lang::Zh);
    if info.expire <= 0 {
        return ExpiryInfo {
            text: tr(lang, "长期有效 · 无到期时间", "No expiry date").to_string(),
            remaining: None,
            tone: ExpiryTone::Never,
        };
    }
    let date = format_date(info.expire);
    if info.expire <= now_secs {
        let text = if zh {
            format!("已于 {date} 过期")
        } else {
            format!("Expired on {date}")
        };
        return ExpiryInfo {
            text,
            remaining: Some(tr(lang, "已过期", "Expired").to_string()),
            tone: ExpiryTone::Expired,
        };
    }
    let left = info.expire - now_secs;
    let days = left / 86_400;
    let remaining = if days >= 1 {
        if zh {
            format!("剩余 {days} 天")
        } else {
            format!("{days} d left")
        }
    } else {
        let hours = (left / 3600).max(1);
        if zh {
            format!("剩余 {hours} 小时")
        } else {
            format!("{hours} h left")
        }
    };
    let text = if zh {
        format!("有效期至 {date}")
    } else {
        format!("Expires {date}")
    };
    ExpiryInfo {
        text,
        remaining: Some(remaining),
        tone: if days <= 7 {
            ExpiryTone::Soon
        } else {
            ExpiryTone::Healthy
        },
    }
}

// ---------------------------------------------------------------------------
// Painting helpers
// ---------------------------------------------------------------------------

/// Alpha-blend `a` towards `b` by `t` (`0..=1`).
pub fn mix(a: Color32, b: Color32, t: f32) -> Color32 {
    let t = t.clamp(0.0, 1.0);
    let lerp = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round() as u8;
    Color32::from_rgba_unmultiplied(
        lerp(a.r(), b.r()),
        lerp(a.g(), b.g()),
        lerp(a.b(), b.b()),
        lerp(a.a(), b.a()),
    )
}

pub fn measure_text(ui: &Ui, text: &str, font: &FontId) -> f32 {
    ui.painter()
        .layout_no_wrap(text.to_owned(), font.clone(), Color32::WHITE)
        .size()
        .x
}

/// Truncate `text` with a trailing ellipsis so it fits in `max_width`.
pub fn ellipsize(ui: &Ui, text: &str, font: &FontId, max_width: f32) -> String {
    if measure_text(ui, text, font) <= max_width {
        return text.to_owned();
    }
    if max_width <= 0.0 {
        return String::new();
    }
    let chars: Vec<char> = text.chars().collect();
    let mut lo = 0usize;
    let mut hi = chars.len();
    while lo < hi {
        let mid = (lo + hi + 1) / 2;
        let mut candidate: String = chars[..mid].iter().collect();
        candidate.push('…');
        if measure_text(ui, &candidate, font) <= max_width {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    let mut out: String = chars[..lo].iter().collect();
    out.push('…');
    out
}

/// Paint text left-aligned at `pos`, returning its width.
pub fn paint_left(ui: &Ui, pos: Pos2, text: &str, font: &FontId, color: Color32) -> f32 {
    let w = measure_text(ui, text, font);
    ui.painter()
        .text(pos, Align2::LEFT_CENTER, text, font.clone(), color);
    w
}

/// Paint text right-aligned so that it ends at `right_x`, returning its width.
pub fn paint_right(ui: &Ui, right_x: f32, y: f32, text: &str, font: &FontId, color: Color32) -> f32 {
    let w = measure_text(ui, text, font);
    ui.painter()
        .text(Pos2::new(right_x, y), Align2::RIGHT_CENTER, text, font.clone(), color);
    w
}

/// Width of a pill that contains `text` with horizontal padding `pad_x`.
pub fn pill_width(ui: &Ui, text: &str, font: &FontId, pad_x: f32) -> f32 {
    measure_text(ui, text, font) + pad_x * 2.0
}

/// Paint a pill whose left edge is `left`, vertically centered on `center_y`.
/// Returns the pill's full width.
pub fn paint_pill(
    ui: &Ui,
    left: f32,
    center_y: f32,
    text: &str,
    font: &FontId,
    fill: Color32,
    fg: Color32,
    height: f32,
    pad_x: f32,
    radius: f32,
) -> f32 {
    let w = measure_text(ui, text, font) + pad_x * 2.0;
    let rect = Rect::from_min_size(
        Pos2::new(left, center_y - height * 0.5),
        egui::vec2(w, height),
    );
    let painter = ui.painter();
    painter.rect_filled(rect, radius, fill);
    painter.text(rect.center(), Align2::CENTER_CENTER, text, font.clone(), fg);
    w
}

/// Paint a pill right-aligned so that it ends at `right`, vertically centered
/// on `center_y`. Returns the pill's full width.
pub fn paint_pill_right(
    ui: &Ui,
    right: f32,
    center_y: f32,
    text: &str,
    font: &FontId,
    fill: Color32,
    fg: Color32,
    height: f32,
    pad_x: f32,
    radius: f32,
) -> f32 {
    let w = measure_text(ui, text, font) + pad_x * 2.0;
    paint_pill(
        ui,
        right - w,
        center_y,
        text,
        font,
        fill,
        fg,
        height,
        pad_x,
        radius,
    );
    w
}

/// Human readable size using the shared formatter (kept here so the page
/// helpers don't need to import `components` directly everywhere).
pub fn bytes(n: u64) -> String {
    components::format_bytes(n)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sub(upload: u64, download: u64, total: u64, expire: i64) -> SubscriptionInfo {
        SubscriptionInfo {
            upload,
            download,
            total,
            expire,
        }
    }

    #[test]
    fn date_formatting_handles_epoch_and_invalid() {
        // Must never panic; invalid values fall back to a dash.
        assert_eq!(format_date(i64::MIN), "—");
        assert_eq!(format_datetime(i64::MIN), "—");
        assert_eq!(format_clock_ms(i64::MIN), "--:--:--");
        assert_eq!(format_datetime(0).len(), 16);
        assert_eq!(format_date(0).len(), 10);
        assert_eq!(format_clock_ms(0).len(), 8);
    }

    #[test]
    fn updated_is_relative_for_recent_updates() {
        let now = 1_700_000_000;
        assert_eq!(format_updated(0, now, Lang::Zh), "尚未更新");
        assert_eq!(format_updated(now - 10, now, Lang::Zh), "刚刚更新");
        assert_eq!(format_updated(now - 120, now, Lang::Zh), "2 分钟前更新");
        assert_eq!(format_updated(now - 7200, now, Lang::Zh), "2 小时前更新");
        assert_eq!(format_updated(now - 86_400 * 3, now, Lang::En), "Updated 3 days ago");
        // Older than 30 days -> absolute date-time.
        assert_eq!(
            format_updated(now - 86_400 * 45, now, Lang::En),
            format_datetime(now - 86_400 * 45)
        );
        // A clock skew into the future also falls back to the absolute time.
        assert_eq!(format_updated(now + 60, now, Lang::Zh), format_datetime(now + 60));
    }

    #[test]
    fn auto_update_uses_the_largest_whole_unit() {
        assert_eq!(format_auto_update(86_400_000, Lang::Zh), "每 24 小时自动更新");
        assert_eq!(format_auto_update(3_600_000, Lang::En), "Auto every 1 h");
        assert_eq!(format_auto_update(90_000, Lang::Zh), "每 90 秒自动更新");
        assert_eq!(format_auto_update(1_800_000, Lang::En), "Auto every 30 min");
        // Not a whole minute -> generic fallback.
        assert_eq!(format_auto_update(90_500, Lang::Zh), "自动更新");
        assert_eq!(format_auto_update(90_500, Lang::En), "Auto-update");
        // Zero is clamped to a sane interval rather than "every 0 s".
        assert_eq!(format_auto_update(0, Lang::En), "Auto every 1 s");
    }

    #[test]
    fn traffic_ratio_and_tones() {
        assert_eq!(traffic_ratio(&sub(0, 0, 0, 0)), None);
        let ratio = traffic_ratio(&sub(10, 40, 100, 0)).expect("quota");
        assert!((ratio - 0.5).abs() < 1e-6);
        assert_eq!(traffic_tone(0.3), TrafficTone::Normal);
        assert_eq!(traffic_tone(0.85), TrafficTone::Warning);
        assert_eq!(traffic_tone(1.0), TrafficTone::Danger);
        assert_eq!(traffic_tone(1.5), TrafficTone::Danger);
        assert_eq!(traffic_percent_text(0.856), "86%");
        assert_eq!(traffic_used(&sub(10, 40, 100, 0)), 50);
    }

    #[test]
    fn expiry_classification() {
        let now = 1_700_000_000;
        let never = expiry_info(&sub(0, 0, 0, 0), now, Lang::En);
        assert_eq!(never.tone, ExpiryTone::Never);
        assert!(never.remaining.is_none());

        let expired = expiry_info(&sub(0, 0, 0, now - 5), now, Lang::Zh);
        assert_eq!(expired.tone, ExpiryTone::Expired);
        assert_eq!(expired.remaining.as_deref(), Some("已过期"));

        let soon = expiry_info(&sub(0, 0, 0, now + 86_400 * 3), now, Lang::Zh);
        assert_eq!(soon.tone, ExpiryTone::Soon);
        assert_eq!(soon.remaining.as_deref(), Some("剩余 3 天"));

        let hours = expiry_info(&sub(0, 0, 0, now + 7200), now, Lang::En);
        assert_eq!(hours.tone, ExpiryTone::Soon);
        assert_eq!(hours.remaining.as_deref(), Some("2 h left"));

        let healthy = expiry_info(&sub(0, 0, 0, now + 86_400 * 30), now, Lang::Zh);
        assert_eq!(healthy.tone, ExpiryTone::Healthy);
        assert_eq!(healthy.remaining.as_deref(), Some("剩余 30 天"));
    }

    #[test]
    fn type_labels_are_localized() {
        assert_eq!(type_label(ProfileType::Url, Lang::Zh), "URL");
        assert_eq!(type_label(ProfileType::File, Lang::Zh), "文件");
        assert_eq!(type_label(ProfileType::File, Lang::En), "File");
        assert_eq!(type_label(ProfileType::Custom, Lang::En), "Custom");
        assert_eq!(kind_description(ProfileType::Url, Lang::Zh), "");
    }

    #[test]
    fn mix_blends_channels() {
        let a = Color32::from_rgb(0, 0, 0);
        let b = Color32::from_rgb(200, 100, 50);
        let m = mix(a, b, 0.5);
        assert_eq!((m.r(), m.g(), m.b()), (100, 50, 25));
        assert_eq!(mix(a, b, 0.0), a);
        assert_eq!(mix(a, b, 1.0), b);
    }
}
