//! Test changed candidates before publication. Recheck the revision and SSH pin under the writer lock.
use super::*;
use base64::{Engine, engine::general_purpose::STANDARD};
use data_mate_vault::mutation::{Secrets, Stage};

impl Service<'_, '_> {
    pub(super) fn mutate(
        &self,
        mut q: Request,
        x: &wire::Exchange<'_>,
        reply: &mut Value,
    ) -> Result<()> {
        let mut m = Mutation::from(q.mutation.take().ok_or(STATE)?);
        if m.profiles.version != 1 {
            return Err(STATE.into());
        }
        let pin = q
            .pin
            .map(|p| -> Result<_> {
                let bytes = STANDARD.decode(p.key).map_err(|_| STATE)?;
                if bytes.len() > 16384 || p.address.len() > 1024 {
                    return Err(STATE.into());
                }
                data_mate_transport::with_host_key(&[], &p.address, &bytes)?;
                Ok((p.address, bytes))
            })
            .transpose()?;
        reply["outcome"] =
            json!({"revision":"","profiles_saved":false,"publication_uncertain":false});
        m.profiles.connections = Snapshot::new(m.profiles.connections, 0)
            .map_err(|_| STATE)?
            .connections;
        let old = self.snapshot(x.cancel)?;
        if old.revision != m.expected {
            return Err(data_mate_storage::REVISION.into());
        }
        let mut create = false;
        for (id, patch) in &m.patches {
            let p = m
                .profiles
                .connections
                .iter()
                .find(|p| p.id == *id)
                .ok_or(mutation::Error::Repair)?;
            let mut secrets = Secrets::default();
            patch.apply(&mut secrets)?;
            create |= secrets != Secrets::default() || p.credential_ref.is_some();
        }
        let mut changed = vec![];
        let mut unlock = false;
        let mut budget = Duration::from_secs(30);
        let mut found =
            q.profile_id.is_empty() || old.connections.iter().any(|p| p.id == q.profile_id);
        for p in &m.profiles.connections {
            let previous = old.connections.iter().find(|c| c.id == p.id);
            if p.credential_ref.as_ref() != previous.and_then(|c| c.credential_ref.as_ref()) {
                return Err(mutation::Error::Binding.into());
            }
            found |= p.id == q.profile_id;
            if p.id == q.profile_id
                || previous.is_none_or(|c| json!(c) != json!(p))
                || m.patches.get(&p.id).is_some_and(|p| !p.is_empty())
            {
                unlock |= p.credential_ref.is_some();
                if let Some(ms) = p
                    .limits
                    .as_ref()
                    .map(|l| l.query_timeout_ms)
                    .filter(|v| *v > 0)
                {
                    budget = budget.min(Duration::from_millis(ms as u64))
                }
                changed.push((p, previous));
            }
        }
        if !found
            || (q.profile_id.is_empty()
                && changed.is_empty()
                && m.profiles.connections.len() >= old.connections.len())
        {
            return Err(STATE.into());
        }
        if unlock || create {
            self.unlock(x, q.interactive, create, Some(&m.expected))?
        }
        let deadline = std::time::Instant::now() + Duration::from_secs(30);
        wire::controlled(x.cancel, Some(budget), |cancel, op| {
            let accesses = {
                let lease = self.lease(cancel)?;
                if lease.with_reader(|r| r.snapshot())?.revision != m.expected {
                    return Err(data_mate_storage::REVISION.into());
                }
                let mut accesses = vec![];
                for (p, previous) in changed {
                    let patch = m.patches.get(&p.id);
                    let mut s = match previous
                        .map(|old| self.repo.credential(&lease, old))
                        .transpose()
                    {
                        Err(repository::Error::Vault(mutation::Error::Missing))
                            if patch.is_some_and(|patch| patch.complete(p)) =>
                        {
                            Secrets::default()
                        }
                        r => r?.unwrap_or_default(),
                    };
                    if let Some(patch) = patch {
                        patch.apply(&mut s)?
                    }
                    let hosts = if p.transport.ssh.is_some() {
                        let raw = known_hosts(lease.read("known_hosts", 1 << 20))?;
                        if let Some((address, key)) = &pin {
                            data_mate_transport::with_host_key(&raw, address, key)?
                        } else {
                            raw
                        }
                    } else {
                        vec![]
                    };
                    accesses.push((p, s, hosts));
                }
                accesses
            };
            for (p, s, hosts) in accesses {
                let _admit = self.admit(op)?;
                self.execute(op, p, &s, &hosts, &old.revision, "test")
                    .map_err(|e| Error::Database(e.failure))?;
            }
            if wire::ready(cancel) {
                return Err("context deadline exceeded".into());
            }
            Ok(())
        })?;
        wire::controlled(
            x.cancel,
            Some(deadline.saturating_duration_since(std::time::Instant::now())),
            |cancel, _| {
                let lease = self.installation.write_lease(Some(cancel))?;
                let mut pin_error = None;
                let result = self.repo.apply(&lease, m, |stage| {
                    if wire::ready(cancel) {
                        return false;
                    }
                    if matches!(stage, Stage::Pin)
                        && let Some((address, key)) = &pin
                    {
                        let update = || -> Result<()> {
                            let raw = known_hosts(lease.read("known_hosts", 1 << 20))?;
                            let updated = data_mate_transport::with_host_key(&raw, address, key)?;
                            if raw != updated {
                                lease.replace_known_hosts(&updated)?
                            }
                            Ok(())
                        };
                        if let Err(e) = update() {
                            pin_error = Some(e);
                            return false;
                        }
                    }
                    true
                });
                if let Some(e) = pin_error {
                    return Err(e);
                }
                if matches!(
                    result,
                    Err(repository::Error::Vault(mutation::Error::Storage(
                        data_mate_storage::COMMIT
                    )))
                ) {
                    reply["outcome"]["publication_uncertain"] = true.into()
                }
                let revision = result?;
                reply["outcome"] = json!({"revision":revision,"profiles_saved":true,"publication_uncertain":false});
                let now = lease.reader()?.snapshot()?;
                for p in &old.connections {
                    if !now
                        .connections
                        .iter()
                        .any(|next| p.id == next.id && json!(p) == json!(next))
                    {
                        self.registry.invalidate(&p.id)
                    }
                }
                Ok(())
            },
        )
    }
}
