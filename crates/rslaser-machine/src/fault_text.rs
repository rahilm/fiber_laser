//! Plain-language headlines for latched faults (`rebuild/rslaser/machine/fault_text.py`).

pub const HEADLINE_IDS: &[(&str, &str)] = &[
    ("link lost", "fault.headline.link_lost"),
    ("interlock door", "fault.headline.interlock_door"),
    ("interlock gas", "fault.headline.interlock_gas"),
    ("interlock laser", "fault.headline.interlock_laser"),
    ("interlock follower", "fault.headline.interlock_follower"),
    ("interlock", "fault.headline.interlock"),
    ("emergency stop", "fault.headline.estop"),
    ("card alarm", "fault.headline.card_alarm"),
    ("underrun", "fault.headline.underrun"),
    ("laser off failed", "fault.headline.laser_off_failed"),
    ("laser_off_failed", "fault.headline.laser_off_failed"),
    ("streaming process", "fault.headline.streaming"),
    ("streaming child", "fault.headline.streaming"),
    ("child_", "fault.headline.streaming"),
    ("refused", "fault.headline.refused"),
    ("unexpected error", "fault.headline.software"),
    ("uncaught exception", "fault.headline.software"),
];

pub const DEFAULT_ID: &str = "fault.headline.default";

pub fn headline_id(reason: &str) -> &'static str {
    let low = reason.to_ascii_lowercase();
    for &(needle, id) in HEADLINE_IDS {
        if low.contains(needle) {
            return id;
        }
    }
    DEFAULT_ID
}

pub fn headline(reason: &str) -> &'static str {
    match headline_id(reason) {
        "fault.headline.link_lost" => "Lost connection to the motion card",
        "fault.headline.interlock_door" => "Safety door or guard is open",
        "fault.headline.interlock_gas" => "Assist gas pressure is low",
        "fault.headline.interlock_laser" => "Laser source reported an alarm",
        "fault.headline.interlock_follower" => "Height follower reported an alarm",
        "fault.headline.interlock" => "Safety interlock tripped",
        "fault.headline.estop" => "Emergency stop was triggered",
        "fault.headline.card_alarm" => "Motion card reported an alarm",
        "fault.headline.underrun" => "Motion stream buffer ran low",
        "fault.headline.laser_off_failed" => "Could not confirm laser turned off",
        "fault.headline.streaming" => "Job streaming process stopped",
        "fault.headline.refused" => "Command refused by safety policy",
        "fault.headline.software" => "Unexpected software error",
        _ => "Machine fault latched",
    }
}
