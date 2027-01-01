//! Optional UTC times. Browsing a month never changes the proposed date.
use super::*;
use chrono::{DateTime, Datelike, Months, Timelike, Utc};

impl State {
    fn instant(&self, key: &str) -> Option<DateTime<Utc>> {
        DateTime::from_timestamp(self.inputs[key].as_i64()?, 0)
    }

    fn month(&self, key: &str, time: DateTime<Utc>) -> chrono::NaiveDate {
        self.calendar
            .as_ref()
            .filter(|(k, _)| k == key)
            .map_or_else(
                || time.date_naive().with_day(1).expect("first of month"),
                |(_, month)| *month,
            )
    }

    pub(super) fn schedule_field(&self, key: &str) -> FlowField {
        let start = key == "start";
        let mut f = FlowField {
            kind: "schedule".into(),
            key: key.into(),
            label: if start {
                self.l("Schedule start", "Start planen")
            } else {
                self.l("Set target time", "Zielzeit festlegen")
            }
            .into(),
            hint: if !start {
                self.l("No target time", "Keine Zielzeit")
            } else if self.mode == "run" {
                self.l("No scheduled start", "Keine Startzeit")
            } else {
                self.l("Immediately after approval", "Sofort nach Freigabe")
            }
            .into(),
            ..Default::default()
        };
        let Some(time) = self.instant(key) else {
            return f;
        };
        f.active = true;
        f.value = time
            .format(if self.de { "%d.%m.%Y" } else { "%d %b %Y" })
            .to_string()
            .into();
        f.clock.hour = time.hour() as i32;
        f.clock.minute = time.minute() as i32;
        if self.calendar.as_ref().is_some_and(|(k, _)| k == key) {
            let month = self.month(key, time);
            let name = if self.de {
                [
                    "Januar",
                    "Februar",
                    "März",
                    "April",
                    "Mai",
                    "Juni",
                    "Juli",
                    "August",
                    "September",
                    "Oktober",
                    "November",
                    "Dezember",
                ][month.month0() as usize]
                    .to_owned()
            } else {
                month.format("%B").to_string()
            };
            f.clock.month = format!("{name} {}", month.year()).into();
            f.clock.offset = month.weekday().num_days_from_monday() as i32;
            f.clock.days = (28..=31)
                .rev()
                .find(|&n| month.with_day(n).is_some())
                .unwrap_or(28) as i32;
            if time.date_naive().with_day(1) == Some(month) {
                f.clock.selected = time.day() as i32;
            }
        }
        f
    }

    pub(super) fn edit_time(&mut self, arg: &str) {
        let Some((key, action)) = arg.split_once(':') else {
            return;
        };
        if !matches!(key, "start" | "target") {
            return;
        }
        let current = self.instant(key);
        if action == "toggle" {
            self.calendar = None;
            let now = Utc::now().timestamp();
            let next_hour = (now / 3600 + 1) * 3600;
            self.inputs[key] = if current.is_some() {
                Value::Null
            } else if key == "start" {
                json!(next_hour)
            } else {
                let base = self.inputs["start"]
                    .as_i64()
                    .filter(|&t| t > now)
                    .unwrap_or(next_hour);
                json!(base + 86400)
            };
            return;
        }
        let Some(time) = current else { return };
        let month = self.month(key, time);
        if matches!(action, "calendar" | "prev" | "next") {
            let page = match action {
                "prev" => month.checked_sub_months(Months::new(1)),
                "next" => month.checked_add_months(Months::new(1)),
                _ if self.calendar.as_ref().is_some_and(|(k, _)| k == key) => None,
                _ => Some(month),
            };
            self.calendar = page
                .filter(|m| (1970..=9999).contains(&m.year()))
                .map(|m| (key.into(), m));
            return;
        }
        let Some((part, value)) = action.split_once(':') else {
            return;
        };
        let Ok(n) = value.parse::<u32>() else { return };
        let changed = match part {
            "hour" => time.with_hour(n),
            "minute" => time.with_minute(n),
            "day" => month.with_day(n).map(|d| d.and_time(time.time()).and_utc()),
            _ => None,
        };
        if let Some(t) = changed {
            self.inputs[key] = json!(t.with_second(0).expect("whole minute").timestamp());
            self.calendar = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    #[test]
    fn workflow_schedule_browsing_preserves_the_original_vote_until_a_day_is_picked() {
        let start = Utc
            .with_ymd_and_hms(2027, 12, 31, 23, 45, 37)
            .single()
            .expect("valid UTC instant")
            .timestamp();
        let mut state = State {
            mode: "run".into(),
            object: json!({"id":8}),
            inputs: json!({"start":start}),
            ..Default::default()
        };
        state.edit_time("start:calendar");
        state.edit_time("start:next");
        state.edit_time("start:next");
        let feb = state.schedule_field("start");
        assert_eq!(feb.clock.month, "February 2028");
        assert_eq!((feb.clock.days, feb.clock.offset), (29, 1));
        assert_eq!(state.propose("schedule").expect("schedule")["start"], start);
        state.edit_time("start:day:29");
        assert_eq!(state.schedule_field("start").value, "29 Feb 2028");
        state.edit_time("start:hour:0");
        state.edit_time("start:minute:8");
        let changed = state.propose("schedule").expect("schedule");
        assert_eq!(
            changed["start"],
            Utc.with_ymd_and_hms(2028, 2, 29, 0, 8, 0)
                .single()
                .expect("valid UTC instant")
                .timestamp()
        );
        assert_eq!(changed["run"], 8);
    }
}
