//! `rslaser-notify`: send-only, rate-limited notification queue (`ntfy`,
//! HMAC-SHA256 signed webhook, SMTP/STARTTLS with no reverse-DNS `getfqdn()`),
//! OS keyring + atomic `0600` file `SecretStore`, and machine/queue `EventWiring`.

pub mod backends;
pub mod core;
pub mod secrets;
pub mod wiring;

pub use backends::{
    CHANNELS, ChannelConfig, ChannelError, SIGNATURE_HEADER, SenderFn, TIMEOUT_S, USER_AGENT,
    check_url, default_senders, header_text, local_hostname, percent_encode_segment, send_email,
    send_ntfy, send_webhook, signature, webhook_body,
};
pub use core::{
    BURST, ClockFn, EVENTS, Notification, Notifier, NotifyCounts, NotifyResult, NotifySettings,
    QUEUE_SIZE, ResultListener, SmtpSecurity, TEST, event_priority, event_tags, make_notification,
    secret_name_for_channel,
};
pub use secrets::{FILE_MODE, KeyringBackend, OsKeyringBackend, SERVICE, SecretError, SecretStore};
pub use wiring::{AlarmInfo, EventWiring, MachineEvent, QueueEntryInfo};
