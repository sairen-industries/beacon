//! Email notifier.
//!
//! Rationale: email is the channel for someone who runs no webhook receiver.
//! Every mail client can read it and every company already has an SMTP
//! server, so one `[notifier.email]` table is enough to be paged. Messages are
//! plain text only: the words come from `notify::text`, which a person reads
//! the same way in any client, and plain text has no markup to escape.
//!
//! A send error takes the scheduler's existing retry and cooldown path: a
//! server that accepts the connection but refuses the recipient is a failed
//! delivery, never a delivered alert.

use std::time::Duration;

use async_trait::async_trait;
use lettre::message::header::ContentType;
use lettre::message::Mailbox;
use lettre::transport::smtp::authentication::Credentials;
use lettre::{AsyncSmtpTransport, AsyncTransport, Message, Tokio1Executor};

use crate::config::{EmailSection, Security};
use crate::notify::{text, AlertEvent, Notifier, NotifyError};

/// The name every error and log line uses for this channel.
const NAME: &str = "email";

/// How long one SMTP connection or reply may take.
const TIMEOUT: Duration = Duration::from_secs(10);

/// Sends every alert as one plain-text email to every recipient.
pub struct EmailNotifier {
    transport: AsyncSmtpTransport<Tokio1Executor>,
    /// The SMTP server's host name, for `Notifier::host`.
    host: String,
    from: Mailbox,
    to: Vec<Mailbox>,
    /// `EmailSection::follow_ups`.
    follow_ups: bool,
}

impl EmailNotifier {
    /// Build a notifier for `section`, which must pass
    /// `EmailSection::validate`.
    ///
    /// Nothing is sent and no connection is opened here.
    pub fn new(section: &EmailSection) -> Result<Self, NotifyError> {
        section.validate().map_err(transport_error)?;
        let from = section
            .from
            .parse::<Mailbox>()
            .map_err(|e| NotifyError::Message(NAME.into(), e.to_string()))?;
        let to = section
            .to
            .iter()
            .map(|to| to.parse::<Mailbox>())
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| NotifyError::Message(NAME.into(), e.to_string()))?;

        let builder = match section.security {
            Security::Starttls => {
                AsyncSmtpTransport::<Tokio1Executor>::starttls_relay(&section.host)
                    .map_err(|e| transport_error(e.to_string()))?
            }
            Security::Tls => AsyncSmtpTransport::<Tokio1Executor>::relay(&section.host)
                .map_err(|e| transport_error(e.to_string()))?,
            Security::Plaintext => {
                AsyncSmtpTransport::<Tokio1Executor>::builder_dangerous(section.host.as_str())
            }
        };
        let mut builder = builder.port(section.port()).timeout(Some(TIMEOUT));
        if let Some(username) = &section.username {
            builder = builder.credentials(Credentials::new(
                username.clone(),
                section.password.clone().unwrap_or_default(),
            ));
        }

        Ok(Self {
            transport: builder.build(),
            host: section.host.clone(),
            from,
            to,
            follow_ups: section.follow_ups,
        })
    }
}

/// A delivery failure that is not a permanent SMTP rejection.
fn transport_error(message: String) -> NotifyError {
    NotifyError::Transport(NAME.into(), message)
}

/// A permanent rejection carries its SMTP code, and a transient 4xx reply
/// is `Deferred`: both came from a server BEACON reached, so neither may
/// read as "could not reach". Only a failure with no SMTP reply is a
/// transport failure. lettre's error text holds the server's reply and never
/// the credentials.
fn send_error(e: lettre::transport::smtp::Error) -> NotifyError {
    match e.status() {
        Some(code) if e.is_permanent() => NotifyError::Rejected(NAME.into(), u16::from(code)),
        Some(_) if e.is_transient() => NotifyError::Deferred(NAME.into(), e.to_string()),
        _ => transport_error(e.to_string()),
    }
}

#[async_trait]
impl Notifier for EmailNotifier {
    fn name(&self) -> &str {
        NAME
    }

    fn host(&self) -> Option<String> {
        Some(self.host.clone())
    }

    fn follow_ups(&self) -> bool {
        self.follow_ups
    }

    async fn send(&self, event: &AlertEvent) -> Result<(), NotifyError> {
        let mut message = Message::builder()
            .from(self.from.clone())
            .subject(text::subject(event))
            .header(ContentType::TEXT_PLAIN);
        for to in &self.to {
            message = message.to(to.clone());
        }
        let message = message
            .body(text::body(event))
            .map_err(|e| NotifyError::Message(NAME.into(), e.to_string()))?;
        self.transport
            .send(message)
            .await
            .map(|_| ())
            .map_err(send_error)
    }
}
