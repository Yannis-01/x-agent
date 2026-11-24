//! 私有状态业务 head 与 Turn 回执同事务提交，签名迁移的基准快照保持独立。

use super::*;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PluginBusinessState {
    pub revision: i64,
    pub state: PluginPrivateState,
}

#[derive(Clone, Copy, Debug)]
pub struct PluginStateCall<'a> {
    pub pin: PluginStatePin<'a>,
    pub activation_revision: u64,
    pub turn_id: &'a str,
    pub session_id: &'a str,
    pub turn_version: i64,
    pub key: &'a str,
    pub input_sha256: &'a str,
}

#[derive(Eq, PartialEq)]
pub enum PluginStateCallPlan {
    Replay(String),
    Run(PluginBusinessState),
}

impl fmt::Debug for PluginStateCallPlan {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Replay(text) => formatter
                .debug_struct("Replay")
                .field("byte_count", &text.len())
                .finish(),
            Self::Run(state) => formatter.debug_tuple("Run").field(state).finish(),
        }
    }
}

impl SqliteStore {
    pub fn load_plugin_business_state(
        &self,
        pin: PluginStatePin<'_>,
    ) -> StorageResult<Option<PluginBusinessState>> {
        pin.validate()?;
        self.with_read_transaction(|db| load_business(db, pin))
    }

    /// 读取与调用身份一致的已提交回执，或返回仍可被 CAS 的同一读事务快照。
    pub fn plan_plugin_state_call(
        &self,
        call: PluginStateCall<'_>,
    ) -> StorageResult<PluginStateCallPlan> {
        call.validate()?;
        self.with_read_transaction(|db| {
            call.require_active_turn(db)?;
            if let Some(receipt) = call.receipt(db)? {
                Ok(PluginStateCallPlan::Replay(receipt))
            } else {
                load_business(db, call.pin)?
                    .map(PluginStateCallPlan::Run)
                    .ok_or_else(conflict)
            }
        })
    }

    /// 提交前重新核对 Turn 与快照。即使调用方断开，已提交回执也避免重复写入。
    pub fn commit_plugin_state_call(
        &self,
        call: PluginStateCall<'_>,
        before: &PluginBusinessState,
        output: &str,
        proposal: Option<&[u8]>,
        still_authorized: impl Fn() -> bool,
    ) -> StorageResult<String> {
        self.commit_plugin_state_call_with_permit(
            call,
            before,
            output,
            proposal,
            still_authorized,
            || Ok(()),
        )
    }

    /// SQLite 持有写锁后才尝试外部发布许可，许可保持到状态和回执原子提交完成。
    /// 依赖的许可必须立即返回，避免与先持外部锁再写 SQLite 的路径互等。
    pub fn commit_plugin_state_call_with_permit<Permit>(
        &self,
        call: PluginStateCall<'_>,
        before: &PluginBusinessState,
        output: &str,
        proposal: Option<&[u8]>,
        still_authorized: impl Fn() -> bool,
        acquire_permit: impl FnOnce() -> StorageResult<Permit>,
    ) -> StorageResult<String> {
        call.validate()?;
        if output.len() > MAX_PLUGIN_STATE_BYTES || !still_authorized() {
            return Err(conflict());
        }
        let proposal = proposal.map(PluginPrivateState::new).transpose()?;
        let mut permit = None;
        let result = self.with_durable_immediate_write_transaction(|tx| {
            call.require_active_turn(tx)?;
            if let Some(receipt) = call.receipt(tx)? {
                return Ok(receipt);
            }
            let current = load_business(tx, call.pin)?.ok_or_else(conflict)?;
            if &current != before || !still_authorized() {
                return Err(conflict());
            }
            let (revision, digest) = if let Some(proposal) = &proposal
                && proposal != &current.state
            {
                let revision = current.revision.checked_add(1).ok_or_else(conflict)?;
                tx.execute(
                    "INSERT INTO plugin_private_state_heads
                       (plugin_id, plugin_version, package_sha256, revision, state_sha256, state_json)
                     VALUES (?1,?2,?3,?4,?5,?6)
                     ON CONFLICT(plugin_id,plugin_version,package_sha256) DO UPDATE SET
                       revision=excluded.revision, state_sha256=excluded.state_sha256,
                       state_json=excluded.state_json",
                    params![call.pin.plugin_id, call.pin.plugin_version, call.pin.package_sha256,
                        revision, proposal.state_sha256, proposal.json],
                )?;
                (revision, &proposal.state_sha256)
            } else {
                (current.revision, &current.state.state_sha256)
            };
            tx.execute(
                "INSERT INTO plugin_state_call_receipts (plugin_id,plugin_version,package_sha256,
                    activation_revision,turn_id,call_key,input_sha256,output,output_sha256,resulting_revision,resulting_sha256)
                 VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11)",
                params![call.pin.plugin_id, call.pin.plugin_version, call.pin.package_sha256,
                    call.activation_revision.to_string(), call.turn_id, call.key, call.input_sha256,
                    output, format!("{:x}", Sha256::digest(output)), revision, digest],
            )?;
            permit = Some(acquire_permit()?);
            if !still_authorized() {
                return Err(conflict());
            }
            Ok(output.to_owned())
        });
        drop(permit);
        result
    }
}

impl PluginStateCall<'_> {
    fn validate(self) -> StorageResult<()> {
        self.pin.validate()?;
        if [self.turn_id, self.session_id, self.key]
            .iter()
            .any(|id| id.is_empty() || id.len() > 128 || id.chars().any(char::is_control))
            || self.turn_version < 0
            || !is_file_digest(self.input_sha256)
        {
            return Err(conflict());
        }
        Ok(())
    }

    fn require_active_turn(self, db: &Connection) -> StorageResult<()> {
        let active: bool = db.query_row(
            "SELECT EXISTS(SELECT 1 FROM turns WHERE turn_id=?1 AND session_id=?2
               AND state='Running' AND state_version=?3)",
            params![self.turn_id, self.session_id, self.turn_version],
            |row| row.get(0),
        )?;
        if active { Ok(()) } else { Err(conflict()) }
    }

    fn receipt(self, db: &Connection) -> StorageResult<Option<String>> {
        let saved: Option<(String, String, String)> = db
            .query_row(
                "SELECT input_sha256,output,output_sha256 FROM plugin_state_call_receipts WHERE plugin_id=?1
               AND plugin_version=?2 AND package_sha256=?3 AND activation_revision=?4
               AND turn_id=?5 AND call_key=?6",
                params![
                    self.pin.plugin_id,
                    self.pin.plugin_version,
                    self.pin.package_sha256,
                    self.activation_revision.to_string(),
                    self.turn_id,
                    self.key
                ],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()?;
        saved
            .map(|(input, output, digest)| {
                if input == self.input_sha256
                    && output.len() <= MAX_PLUGIN_STATE_BYTES
                    && digest == format!("{:x}", Sha256::digest(&output))
                {
                    Ok(output)
                } else {
                    Err(conflict())
                }
            })
            .transpose()
    }
}

pub(super) fn load_business(
    db: &Connection,
    pin: PluginStatePin<'_>,
) -> StorageResult<Option<PluginBusinessState>> {
    let Some(base) = load(db, pin)? else {
        return Ok(None);
    };
    let head: Option<(i64, String, Vec<u8>)> = db
        .query_row(
            "SELECT revision,state_sha256,state_json FROM plugin_private_state_heads
           WHERE plugin_id=?1 AND plugin_version=?2 AND package_sha256=?3",
            params![pin.plugin_id, pin.plugin_version, pin.package_sha256],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()?;
    match head {
        Some((revision, digest, bytes)) if revision > 0 => Ok(Some(PluginBusinessState {
            revision,
            state: PluginPrivateState::checked(&bytes, &digest)?,
        })),
        Some(_) => Err(conflict()),
        None => Ok(Some(PluginBusinessState {
            revision: 0,
            state: base,
        })),
    }
}
