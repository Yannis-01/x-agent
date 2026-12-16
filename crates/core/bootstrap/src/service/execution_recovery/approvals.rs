//! A live Ask and a committed transfer are mutually exclusive. Only the
//! client that wins this transaction may continue to the tool guard.
use super::*;
use core_runtime_services::recovery::TurnPoint;

fn binding(digest: &str, call: &str, proof: &[u8]) -> Result<String, Error> {
    TurnPoint::digest(&("approval-v1", digest, call, proof)).ok_or(Error::UnsafeResume)
}

impl Journal {
    /// Read only a committed roster for *this* ticket. Permission callbacks
    /// reenter the journal, so copying the IDs and dropping the lock is essential.
    pub(in crate::service) fn committed_dialogs(
        &self,
        ticket: &[u8; 32],
    ) -> Result<Vec<(String, String)>, Error> {
        self.transaction(|db| {
            let mut q = db
                .prepare(
                    "SELECT i.session,a.proof FROM inputs i
                JOIN approval_points a USING(session,submission)
                JOIN turn_points p USING(session,submission,run,attempt)
                JOIN handoff_decision d USING(boot)
                WHERE i.boot=? AND d.ticket=? AND d.committed=1 AND i.phase='suspended'",
                )
                .map_err(unavailable)?;
            let mut dialogs = Vec::new();
            let mut rows = q
                .query(params![self.boot, ticket.as_slice()])
                .map_err(unavailable)?;
            while let Some(row) = rows.next().map_err(unavailable)? {
                let data = row.get::<_, Vec<u8>>(1).map_err(unavailable)?;
                let proof: serde_json::Value =
                    serde_json::from_slice(&data).map_err(|_| Error::UnsafeResume)?;
                let id = proof
                    .pointer("/tool/approval_id")
                    .and_then(|id| id.as_str())
                    .filter(|id| !id.is_empty())
                    .ok_or(Error::UnsafeResume)?;
                dialogs.push((row.get::<_, String>(0).map_err(unavailable)?, id.to_owned()));
            }
            Ok(dialogs)
        })
    }

    pub(super) fn seal_approvals(&self, db: &Connection) -> Result<(), Error> {
        let mut q = db
            .prepare(
                "SELECT session,submission FROM inputs
            WHERE boot=? AND phase='approval'",
            )
            .map_err(unavailable)?;
        let pending = q
            .query_map([&self.boot], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
            })
            .map_err(unavailable)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(unavailable)?;
        for (session, sub) in pending {
            self.device_for(db, &session, &sub)?;
            self.report_execution(db, &session, &sub, true)?;
            let count=db.execute("UPDATE evidence AS e SET state='not_executed'
                WHERE session=? AND submission=? AND state='awaiting'
                    AND EXISTS(SELECT 1 FROM inputs i JOIN approval_points a USING(session,submission)
                        WHERE i.session=e.session AND i.submission=e.submission AND e.attempt=i.attempt
                        AND e.run=i.run AND a.call=e.call)",params![session,sub]).map_err(unavailable)?;
            if count != 1 {
                return Err(Error::UnsafeResume);
            }
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn approval_transition(
        &self,
        db: &Connection,
        key: &Key,
        old: &str,
        phase: Phase,
        run: &str,
        workspace: &str,
        boundary: TurnBoundary,
    ) -> Result<Phase, Error> {
        let session = key.session_id.to_string();
        let sub = key.submission_id.to_string();
        let set_phase = |value: &str| {
            db.execute(
                "UPDATE inputs SET phase=? WHERE session=? AND submission=?",
                params![value, session, sub],
            )
            .map_err(unavailable)
        };
        let remove_point = || {
            db.execute(
                "DELETE FROM turn_points WHERE session=? AND submission=?",
                params![session, sub],
            )
            .map_err(unavailable)
        };
        match (old, phase, boundary) {
            (
                "running",
                Phase::Waiting,
                TurnBoundary::AwaitApproval {
                    mut point,
                    call,
                    proof,
                },
            ) => {
                if point.digest.is_empty()
                    || call.trim().is_empty()
                    || !proof.is_object()
                    || blocked(db, workspace)?
                {
                    return Err(Error::UnsafeResume);
                }
                self.device_for(db, &session, &sub)?;
                self.report_execution(db, &session, &sub, true)?;
                let data = serde_json::to_vec(&proof).map_err(|_| Error::UnsafeResume)?;
                point.digest = binding(&point.digest, &call, &data)?;
                // A freshly minted dialog may atomically replace an imported
                // proof. A different invocation cannot consume that proof.
                db.execute(
                    "DELETE FROM turn_points
                    WHERE session=?1 AND submission=?2 AND attempt=?3 AND run=?4
                      AND EXISTS(SELECT 1 FROM approval_points
                        WHERE session=?1 AND submission=?2 AND call=?5)",
                    params![session, sub, key.attempt, run, call],
                )
                .map_err(unavailable)?;
                save_turn(db, key, run, point, Some(&call))?;
                let changed = db
                    .execute(
                        "UPDATE evidence SET state='awaiting' WHERE session=? AND submission=?
                    AND attempt=? AND run=? AND call=? AND state='started'",
                        params![session, sub, key.attempt, run, call],
                    )
                    .map_err(unavailable)?;
                if changed != 1 {
                    return Err(Error::UnsafeResume);
                }
                db.execute(
                    "INSERT INTO approval_points(session,submission,call,proof) VALUES(?,?,?,?)",
                    params![session, sub, call, data],
                )
                .map_err(unavailable)?;
                set_phase("approval")?;
                Ok(Phase::Waiting)
            }
            ("suspended", Phase::Running, TurnBoundary::ResolveApproval(_)) => Ok(Phase::Queued),
            ("approval", Phase::Running, TurnBoundary::ResolveApproval(call)) => {
                if blocked(db, workspace)? {
                    return Err(Error::UnsafeResume);
                }
                let changed = db
                    .execute(
                        "UPDATE evidence SET state='started' WHERE session=? AND submission=?
                    AND attempt=? AND run=? AND call=? AND state='awaiting'",
                        params![session, sub, key.attempt, run, call],
                    )
                    .map_err(unavailable)?;
                if changed != 1 || remove_point()? != 1 {
                    return Err(Error::UnsafeResume);
                }
                set_phase("running")?;
                Ok(Phase::Running)
            }
            (
                "running",
                Phase::Running,
                TurnBoundary::VerifyApproval {
                    digest,
                    call,
                    proof,
                },
            ) => {
                let (data,expected)=db.query_row(
                    "SELECT a.proof,p.digest FROM approval_points a JOIN turn_points p USING(session,submission)
                     JOIN evidence e ON e.session=p.session AND e.submission=p.submission
                        AND e.attempt=p.attempt AND e.run=p.run AND e.call=a.call
                     WHERE a.session=? AND a.submission=? AND a.call=? AND p.attempt<?
                        AND e.state='not_executed' AND NOT EXISTS(
                          SELECT 1 FROM evidence WHERE session=a.session AND submission=a.submission
                           AND state IN ('unknown','started','awaiting'))",
                    params![session,sub,call,key.attempt],
                    |r|Ok((r.get::<_,Vec<u8>>(0)?,r.get::<_,String>(1)?)))
                    .optional().map_err(unavailable)?.ok_or(Error::UnsafeResume)?;
                if binding(&digest, &call, &data)? != expected || blocked(db, workspace)? {
                    return Err(Error::UnsafeResume);
                }
                // Bind the imported point to this attempt before handing out
                // its proof. The execution gate remains closed until re-Ask.
                if db
                    .execute(
                        "UPDATE turn_points SET attempt=?,run=? WHERE session=? AND submission=?",
                        params![key.attempt, run, session, sub],
                    )
                    .map_err(unavailable)?
                    != 1
                {
                    return Err(Error::UnsafeResume);
                }
                proof
                    .set(serde_json::from_slice(&data).map_err(|_| Error::UnsafeResume)?)
                    .map_err(|_| Error::InvalidOperation)?;
                Ok(Phase::Running)
            }
            _ => Err(Error::StaleAttempt),
        }
    }
}
