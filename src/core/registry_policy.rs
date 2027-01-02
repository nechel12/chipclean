//! Registry consent belongs to an interactive SID, session, privilege level and
//! physical view. No identity is serialized or inferred from an HKCU handle.
use super::registry::RegistryHive;
use super::registry_editor::{EditorHive, RegistryView};
use crate::i18n::tr;
use anyhow::{Context, Result, bail};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Actor {
    sid: String,
    session: u32,
    elevated: bool,
}

impl Actor {
    pub(crate) fn current() -> Result<Self> {
        let (sid, session, elevated) =
            crate::win::unelevated::registry_actor_identity().context(no_actor())?;
        Ok(Self {
            sid,
            session,
            elevated,
        })
    }

    pub(crate) fn check_against(&self, current: Result<Self>) -> Result<()> {
        if current? != *self {
            bail!(tr(
                "Пользователь, сеанс или права изменились. Повторите проверку.",
                "User, session or privilege level changed. Run a fresh scan or preview."
            ));
        }
        Ok(())
    }

    pub(crate) fn auto_hive(&self) -> RegistryHive {
        if self.elevated {
            RegistryHive::LocalMachine
        } else {
            RegistryHive::CurrentUser
        }
    }

    pub(crate) fn manual_target(&self, hive: EditorHive, path: &str) -> bool {
        match hive {
            // Explicit editor imports, unlike automatic cleanup, may target
            // this same user's HKCU at high integrity after confirmation.
            EditorHive::Hkcu => true,
            EditorHive::Hklm => self.elevated,
            // Do not mistake SID_Classes or a textual SID prefix for this hive.
            EditorHive::Hku => path
                .split('\\')
                .next()
                .is_some_and(|s| s.eq_ignore_ascii_case(&self.sid)),
            EditorHive::Hkcr | EditorHive::Hkcc => false,
        }
    }

    #[cfg(test)]
    pub(crate) fn fixture_admin() -> Self {
        Self {
            elevated: true,
            ..Self::fixture_user()
        }
    }

    #[cfg(test)]
    pub(crate) fn fixture_user() -> Self {
        Self {
            sid: "S-1-5-21-1-2-3-1001".into(),
            session: 8,
            elevated: false,
        }
    }
}

pub(crate) fn no_actor() -> &'static str {
    tr(
        "Только проверка: не подтверждены пользователь, сеанс и уровень прав.",
        "Scan only: the interactive user, session or privilege level could not be verified.",
    )
}

pub(crate) fn no_auto(hive: RegistryHive) -> &'static str {
    match hive {
        RegistryHive::CurrentUser => tr(
            "Только проверка HKCU: автоматические изменения требуют обычного процесса того же пользователя без повышения и UIAccess.",
            "HKCU scan only: automatic changes require this user's ordinary, non-elevated medium-integrity process without UIAccess.",
        ),
        RegistryHive::LocalMachine => tr(
            "Только проверка HKLM: для изменения нужно подтверждённое повышение того же пользователя.",
            "HKLM scan only: changes require the same interactive user's verified elevated process.",
        ),
    }
}

pub(crate) fn manual_blocked() -> &'static str {
    tr(
        "Только просмотр: проверьте пользователя и представление. Доступны HKCU и собственный SID в HKU; HKLM требует повышения. Другие профили, HKCR и HKCC недоступны для записи.",
        "Preview only: verify the user and registry view. Only HKCU and your own SID in HKU are writable; HKLM requires elevation. Other users, HKCR and HKCC are read-only.",
    )
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct BoundView {
    pub(crate) actor: Actor,
    pub(crate) view: RegistryView,
}

impl BoundView {
    pub(crate) fn new(actor: Actor, view: RegistryView) -> Result<Self> {
        if view == RegistryView::Native {
            bail!(tr(
                "Для записи нужно конкретное 32- или 64-битное представление.",
                "A registry write requires an explicit 32-bit or 64-bit view."
            ));
        }
        Ok(Self { actor, view })
    }
    pub(crate) fn verify(&self, actor: Result<Actor>, view: RegistryView) -> Result<()> {
        if self.view != view {
            bail!(tr(
                "Представление изменилось. Нужен новый предпросмотр.",
                "The registry view changed. Open a new preview."
            ));
        }
        self.actor.check_against(actor)
    }
}

/// Authority loss revokes this operation permanently, even if the original
/// desktop or token becomes visible again partway through the same batch.
pub(crate) struct LiveConsent<'a> {
    bound: &'a BoundView,
    read_actor: &'a dyn Fn() -> Result<Actor>,
    revoked: std::cell::Cell<bool>,
}

impl<'a> LiveConsent<'a> {
    pub(crate) fn new(bound: &'a BoundView, read_actor: &'a dyn Fn() -> Result<Actor>) -> Self {
        Self {
            bound,
            read_actor,
            revoked: std::cell::Cell::new(false),
        }
    }
    pub(crate) fn check(&self, view: RegistryView) -> Result<()> {
        if self.revoked.get() {
            bail!(tr(
                "Разрешение этой операции отозвано. Откройте новый просмотр.",
                "This operation's consent has been revoked. Start a new preview."
            ));
        }
        let result = self.bound.verify((self.read_actor)(), view);
        if result.is_err() {
            self.revoked.set(true);
        }
        result
    }
    pub(crate) fn revoked(&self) -> bool {
        self.revoked.get()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn loss_of_actor_revokes_the_batch_even_if_the_actor_reappears() {
        let actor = Actor::fixture_user();
        let bound = BoundView::new(actor.clone(), RegistryView::Wow32).unwrap();
        let available = std::cell::Cell::new(true);
        let source = || {
            if available.get() {
                Ok(actor.clone())
            } else {
                Err(anyhow::anyhow!("unknown"))
            }
        };
        let live = LiveConsent::new(&bound, &source);
        assert!(live.check(RegistryView::Wow32).is_ok());
        available.set(false);
        assert!(live.check(RegistryView::Wow32).is_err());
        available.set(true);
        assert!(live.revoked());
        assert!(live.check(RegistryView::Wow32).is_err());
        assert!(
            LiveConsent::new(&bound, &source)
                .check(RegistryView::Wow32)
                .is_ok()
        );
    }
    #[test]
    fn auto_scope_and_manual_scope_are_deliberately_different() {
        let user = Actor::fixture_user();
        let admin = Actor {
            elevated: true,
            ..user.clone()
        };
        assert_eq!(user.auto_hive(), RegistryHive::CurrentUser);
        assert_eq!(admin.auto_hive(), RegistryHive::LocalMachine);
        for actor in [&user, &admin] {
            assert!(actor.manual_target(EditorHive::Hkcu, "Software"));
            assert!(actor.manual_target(EditorHive::Hku, &format!("{}\\Software", user.sid)));
            for path in [
                "",
                ".DEFAULT",
                "S-1-5-18",
                "S-1-5-21-1-2-3-10010\\Software",
                "S-1-5-21-1-2-3-1001_Classes\\Software",
            ] {
                assert!(!actor.manual_target(EditorHive::Hku, path));
            }
            assert!(!actor.manual_target(EditorHive::Hkcr, "CLSID"));
            assert!(!actor.manual_target(EditorHive::Hkcc, "Software"));
        }
        assert!(!user.manual_target(EditorHive::Hklm, "Software"));
        assert!(admin.manual_target(EditorHive::Hklm, "Software"));
    }

    #[test]
    fn stale_consent_fails_closed_for_each_identity_dimension_and_view() {
        let saved = Actor::fixture_user();
        let scope = BoundView::new(saved.clone(), RegistryView::Wow32).unwrap();
        assert!(scope.verify(Ok(saved.clone()), RegistryView::Wow32).is_ok());
        for actual in [
            Err(anyhow::anyhow!("unknown")),
            Ok(Actor {
                sid: "S-1-5-21-9".into(),
                ..saved.clone()
            }),
            Ok(Actor {
                session: saved.session + 1,
                ..saved.clone()
            }),
            Ok(Actor {
                elevated: true,
                ..saved.clone()
            }),
        ] {
            assert!(scope.verify(actual, RegistryView::Wow32).is_err());
        }
        assert!(
            scope
                .verify(Ok(saved.clone()), RegistryView::Wow64)
                .is_err()
        );
        assert!(
            scope
                .verify(Ok(saved.clone()), RegistryView::Native)
                .is_err()
        );
        assert!(BoundView::new(saved, RegistryView::Native).is_err());
    }
}
