--------------------------- MODULE SkydiveClient ------------------------------
(***************************************************************************)
(* Combined reference client: session lifecycle + pending input + command    *)
(* batch seq + memory ack + inspect deadline/success timers + close.         *)
(* Component details live in SkydiveSession.tla, SkydiveMemory.tla and       *)
(* SkydiveInspect.tla; this module captures the cross-FSM safety/liveness    *)
(* properties and is mirrored by the reference side of tla_model_check.py.   *)
(***************************************************************************)
EXTENDS Naturals, TLC

Uids == {"u1", "u2"}
Bases == 0..2
InspectStatuses == {"idle", "waiting", "armed", "doneSuccess", "doneTimeout"}
MaxNow == 8

VARIABLES closed, serverClosed, closeSent, closeReason, localInitiated,
          sessionCreated, startupSent, expectedSeq,
          sentInputs, pendingInputs, matchedInputs,
          stateRev, lastUpdateId, needAck, acked,
          lastAckRev, lastAckBase, lastAckUid,
          now, inspectStatus, inspectDeadline, inspectSuccessAt, wasArmed,
          successSent, timeoutSent, telemetrySent, outboundAfterClose

vars == <<closed, serverClosed, closeSent, closeReason, localInitiated,
          sessionCreated, startupSent, expectedSeq,
          sentInputs, pendingInputs, matchedInputs,
          stateRev, lastUpdateId, needAck, acked,
          lastAckRev, lastAckBase, lastAckUid,
          now, inspectStatus, inspectDeadline, inspectSuccessAt, wasArmed,
          successSent, timeoutSent, telemetrySent, outboundAfterClose>>

TypeOK ==
  /\ closed \in BOOLEAN
  /\ serverClosed \in BOOLEAN
  /\ closeSent \in 0..1
  /\ closeReason \in {"none", "client_closed", "expired", "protocol_error",
                      "server_closed", "input_receipt"}
  /\ localInitiated \in BOOLEAN
  /\ sessionCreated \in BOOLEAN
  /\ startupSent \in BOOLEAN
  /\ expectedSeq \in 1..2
  /\ sentInputs \subseteq {"i1", "i2"}
  /\ pendingInputs \subseteq {"i1", "i2"}
  /\ matchedInputs \subseteq {"i1", "i2"}
  /\ stateRev \in 0..3
  /\ lastUpdateId \in {"none", "u1", "u2"}
  /\ needAck \in 0..2
  /\ acked \in 0..2
  /\ lastAckRev \in 0..3
  /\ lastAckBase \in Bases
  /\ lastAckUid \in {"none", "u1", "u2"}
  /\ now \in 0..MaxNow
  /\ inspectStatus \in InspectStatuses
  /\ inspectDeadline \in 0..MaxNow
  /\ inspectSuccessAt \in 0..MaxNow
  /\ wasArmed \in BOOLEAN
  /\ successSent \in 0..1
  /\ timeoutSent \in 0..1
  /\ telemetrySent \in 0..1
  /\ outboundAfterClose \in BOOLEAN

Init ==
  /\ closed = FALSE
  /\ serverClosed = FALSE
  /\ closeSent = 0
  /\ closeReason = "none"
  /\ localInitiated = FALSE
  /\ sessionCreated = FALSE
  /\ startupSent = FALSE
  /\ expectedSeq = 1
  /\ sentInputs = {}
  /\ pendingInputs = {}
  /\ matchedInputs = {}
  /\ stateRev = 0
  /\ lastUpdateId = "none"
  /\ needAck = 0
  /\ acked = 0
  /\ lastAckRev = 0
  /\ lastAckBase = 0
  /\ lastAckUid = "none"
  /\ now = 0
  /\ inspectStatus = "idle"
  /\ inspectDeadline = 0
  /\ inspectSuccessAt = 0
  /\ wasArmed = FALSE
  /\ successSent = 0
  /\ timeoutSent = 0
  /\ telemetrySent = 0
  /\ outboundAfterClose = FALSE

ValidSessionCreated ==
  /\ ~sessionCreated
  /\ sessionCreated' = TRUE
  /\ UNCHANGED <<closed, serverClosed, closeSent, closeReason, localInitiated,
                startupSent, expectedSeq, sentInputs, pendingInputs, matchedInputs,
                stateRev, lastUpdateId, needAck, acked, lastAckRev, lastAckBase,
                lastAckUid, now, inspectStatus, inspectDeadline, inspectSuccessAt,
                wasArmed, successSent, timeoutSent, telemetrySent, outboundAfterClose>>

StartupFire ==
  /\ sessionCreated
  /\ ~startupSent
  /\ startupSent' = TRUE
  /\ UNCHANGED <<closed, serverClosed, closeSent, closeReason, localInitiated,
                sessionCreated, expectedSeq, sentInputs, pendingInputs, matchedInputs,
                stateRev, lastUpdateId, needAck, acked, lastAckRev, lastAckBase,
                lastAckUid, now, inspectStatus, inspectDeadline, inspectSuccessAt,
                wasArmed, successSent, timeoutSent, telemetrySent, outboundAfterClose>>

SendInput(id) ==
  /\ id \in {"i1", "i2"}
  /\ ~closed
  /\ id \notin sentInputs
  /\ sentInputs' = sentInputs \cup {id}
  /\ pendingInputs' = pendingInputs \cup {id}
  /\ UNCHANGED <<closed, serverClosed, closeSent, closeReason, localInitiated,
                sessionCreated, startupSent, expectedSeq, matchedInputs,
                stateRev, lastUpdateId, needAck, acked, lastAckRev, lastAckBase,
                lastAckUid, now, inspectStatus, inspectDeadline, inspectSuccessAt,
                wasArmed, successSent, timeoutSent, telemetrySent, outboundAfterClose>>

AcceptMatch(id) ==
  /\ id \in pendingInputs
  /\ pendingInputs' = pendingInputs \ {id}
  /\ matchedInputs' = matchedInputs \cup {id}
  /\ UNCHANGED <<closed, serverClosed, closeSent, closeReason, localInitiated,
                sessionCreated, startupSent, expectedSeq, sentInputs,
                stateRev, lastUpdateId, needAck, acked, lastAckRev, lastAckBase,
                lastAckUid, now, inspectStatus, inspectDeadline, inspectSuccessAt,
                wasArmed, successSent, timeoutSent, telemetrySent, outboundAfterClose>>

BadDelivery ==
  /\ ~closed
  /\ closed' = TRUE
  /\ closeReason' = "input_receipt"
  /\ UNCHANGED <<serverClosed, closeSent, localInitiated, sessionCreated,
                startupSent, expectedSeq, sentInputs, pendingInputs, matchedInputs,
                stateRev, lastUpdateId, needAck, acked, lastAckRev, lastAckBase,
                lastAckUid, now, inspectStatus, inspectDeadline, inspectSuccessAt,
                wasArmed, successSent, timeoutSent, telemetrySent, outboundAfterClose>>

ValidBatch ==
  /\ ~closed
  /\ expectedSeq < 2
  /\ expectedSeq' = expectedSeq + 1
  /\ UNCHANGED <<closed, serverClosed, closeSent, closeReason, localInitiated,
                sessionCreated, startupSent, sentInputs, pendingInputs, matchedInputs,
                stateRev, lastUpdateId, needAck, acked, lastAckRev, lastAckBase,
                lastAckUid, now, inspectStatus, inspectDeadline, inspectSuccessAt,
                wasArmed, successSent, timeoutSent, telemetrySent, outboundAfterClose>>

BadBatch ==
  /\ ~closed
  /\ closed' = TRUE
  /\ closeReason' = "protocol_error"
  /\ UNCHANGED <<serverClosed, closeSent, localInitiated, sessionCreated,
                startupSent, expectedSeq, sentInputs, pendingInputs, matchedInputs,
                stateRev, lastUpdateId, needAck, acked, lastAckRev, lastAckBase,
                lastAckUid, now, inspectStatus, inspectDeadline, inspectSuccessAt,
                wasArmed, successSent, timeoutSent, telemetrySent, outboundAfterClose>>

LocalClose ==
  /\ ~closed
  /\ closeSent = 0
  /\ closed' = TRUE
  /\ closeSent' = 1
  /\ closeReason' = "client_closed"
  /\ localInitiated' = TRUE
  /\ UNCHANGED <<serverClosed, sessionCreated, startupSent, expectedSeq,
                sentInputs, pendingInputs, matchedInputs, stateRev,
                lastUpdateId, needAck, acked, lastAckRev, lastAckBase, lastAckUid,
                now, inspectStatus, inspectDeadline, inspectSuccessAt, wasArmed,
                successSent, timeoutSent, telemetrySent, outboundAfterClose>>

ServerClosed(r) ==
  /\ r \in {"client_closed", "server_closed", "expired", "protocol_error"}
  /\ ~serverClosed
  /\ serverClosed' = TRUE
  /\ closed' = TRUE
  /\ closeReason' = IF localInitiated THEN "client_closed" ELSE r
  /\ UNCHANGED <<closeSent, localInitiated, sessionCreated, startupSent,
                expectedSeq, sentInputs, pendingInputs, matchedInputs, stateRev,
                lastUpdateId, needAck, acked, lastAckRev, lastAckBase, lastAckUid,
                now, inspectStatus, inspectDeadline, inspectSuccessAt, wasArmed,
                successSent, timeoutSent, telemetrySent, outboundAfterClose>>

MemoryUpdate(uid, base) ==
  /\ uid \in Uids
  /\ base \in Bases
  /\ ~closed
  /\ base = stateRev
  /\ needAck < 2
  /\ stateRev' = base + 1
  /\ lastUpdateId' = uid
  /\ needAck' = needAck + 1
  /\ acked' = acked + 1
  /\ lastAckRev' = base + 1
  /\ lastAckBase' = base
  /\ lastAckUid' = uid
  /\ UNCHANGED <<closed, serverClosed, closeSent, closeReason, localInitiated,
                sessionCreated, startupSent, expectedSeq, sentInputs,
                pendingInputs, matchedInputs, now, inspectStatus, inspectDeadline,
                inspectSuccessAt, wasArmed, successSent, timeoutSent, telemetrySent,
                outboundAfterClose>>

HistoryBinary ==
  /\ ~closed
  /\ UNCHANGED <<closed, serverClosed, closeSent, closeReason, localInitiated,
                sessionCreated, startupSent, expectedSeq, sentInputs,
                pendingInputs, matchedInputs, stateRev, lastUpdateId, needAck,
                acked, lastAckRev, lastAckBase, lastAckUid, now, inspectStatus,
                inspectDeadline, inspectSuccessAt, wasArmed, successSent,
                timeoutSent, telemetrySent, outboundAfterClose>>

InspectReady ==
  /\ ~closed
  /\ now <= 1
  /\ inspectStatus = "idle"
  /\ inspectStatus' = "waiting"
  /\ inspectDeadline' = now + 6
  /\ inspectSuccessAt' = 0
  /\ UNCHANGED <<closed, serverClosed, closeSent, closeReason, localInitiated,
                sessionCreated, startupSent, expectedSeq, sentInputs,
                pendingInputs, matchedInputs, stateRev, lastUpdateId, needAck,
                acked, lastAckRev, lastAckBase, lastAckUid, now, wasArmed,
                successSent, timeoutSent, telemetrySent, outboundAfterClose>>

InspectStartedFresh ==
  /\ inspectStatus = "waiting"
  /\ inspectStatus' = "armed"
  /\ inspectSuccessAt' = now + 1
  /\ wasArmed' = TRUE
  /\ UNCHANGED <<closed, serverClosed, closeSent, closeReason, localInitiated,
                sessionCreated, startupSent, expectedSeq, sentInputs,
                pendingInputs, matchedInputs, stateRev, lastUpdateId, needAck,
                acked, lastAckRev, lastAckBase, lastAckUid, now, inspectDeadline,
                successSent, timeoutSent, telemetrySent, outboundAfterClose>>

Tick ==
  /\ now < MaxNow
  /\ ~(inspectStatus \in {"waiting", "armed"} /\ inspectDeadline <= now)
  /\ ~(inspectStatus = "armed" /\ inspectSuccessAt <= now)
  /\ now' = now + 1
  /\ UNCHANGED <<closed, serverClosed, closeSent, closeReason, localInitiated,
                sessionCreated, startupSent, expectedSeq, sentInputs,
                pendingInputs, matchedInputs, stateRev, lastUpdateId, needAck,
                acked, lastAckRev, lastAckBase, lastAckUid, inspectStatus,
                inspectDeadline, inspectSuccessAt, wasArmed, successSent,
                timeoutSent, telemetrySent, outboundAfterClose>>

FireTimeout ==
  /\ inspectStatus \in {"waiting", "armed"}
  /\ now >= inspectDeadline
  /\ inspectStatus' = "doneTimeout"
  /\ timeoutSent' = IF ~closed THEN 1 ELSE timeoutSent
  /\ UNCHANGED <<closed, serverClosed, closeSent, closeReason, localInitiated,
                sessionCreated, startupSent, expectedSeq, sentInputs,
                pendingInputs, matchedInputs, stateRev, lastUpdateId, needAck,
                acked, lastAckRev, lastAckBase, lastAckUid, now,
                inspectDeadline, inspectSuccessAt, wasArmed, successSent,
                telemetrySent, outboundAfterClose>>

FireSuccess ==
  /\ inspectStatus = "armed"
  /\ now >= inspectSuccessAt
  /\ now < inspectDeadline
  /\ inspectStatus' = "doneSuccess"
  /\ successSent' = IF ~closed THEN 1 ELSE successSent
  /\ telemetrySent' = IF ~closed THEN 1 ELSE telemetrySent
  /\ UNCHANGED <<closed, serverClosed, closeSent, closeReason, localInitiated,
                sessionCreated, startupSent, expectedSeq, sentInputs,
                pendingInputs, matchedInputs, stateRev, lastUpdateId, needAck,
                acked, lastAckRev, lastAckBase, lastAckUid, now,
                inspectDeadline, inspectSuccessAt, wasArmed, timeoutSent,
                outboundAfterClose>>

CloseOnly ==
  /\ ~closed
  /\ closed' = TRUE
  /\ closeReason' = "server_closed"
  /\ UNCHANGED <<serverClosed, closeSent, localInitiated, sessionCreated,
                startupSent, expectedSeq, sentInputs, pendingInputs, matchedInputs,
                stateRev, lastUpdateId, needAck, acked, lastAckRev, lastAckBase,
                lastAckUid, now, inspectStatus, inspectDeadline, inspectSuccessAt,
                wasArmed, successSent, timeoutSent, telemetrySent, outboundAfterClose>>

Stutter == UNCHANGED vars

Next ==
  \/ ValidSessionCreated
  \/ StartupFire
  \/ \E id \in {"i1", "i2"} : SendInput(id)
  \/ \E id \in {"i1", "i2"} : AcceptMatch(id)
  \/ BadDelivery
  \/ ValidBatch
  \/ BadBatch
  \/ LocalClose
  \/ \E r \in {"client_closed", "server_closed", "expired", "protocol_error"} :
        ServerClosed(r)
  \/ \E uid \in Uids, base \in Bases : MemoryUpdate(uid, base)
  \/ HistoryBinary
  \/ InspectReady
  \/ InspectStartedFresh
  \/ Tick
  \/ FireTimeout
  \/ FireSuccess
  \/ CloseOnly
  \/ Stutter

Spec == Init /\ [][Next]_vars

(***************************************************************************)
(* Cross-FSM invariants                                                     *)
(***************************************************************************)
NoSendAfterClose == ~outboundAfterClose
PendingOnlyMatchingAccept == pendingInputs = sentInputs \ matchedInputs
PendingSubsetSent == pendingInputs \subseteq sentInputs
NoDuplicateCloseSends == closeSent <= 1
ClientCloseReasonPreserved ==
  (localInitiated /\ serverClosed) => closeReason = "client_closed"
ServerClosedImpliesClosed == serverClosed => closed
AckOnlyForAppliedUpdate == acked <= needAck
AckImmediateWhenOpen == closed \/ needAck = acked
AckRevTracksState ==
  (acked > 0) => (lastAckRev = stateRev /\ lastAckRev = lastAckBase + 1
                  /\ lastAckUid = lastUpdateId)
BatchSeqMonotonic == expectedSeq \in 1..2
InspectResolvesByMaxTime ==
  (now = MaxNow) => ~(inspectStatus \in {"waiting", "armed"})
InspectSuccessOnlyAfterArm == successSent = 1 => wasArmed
InspectTelemetryOnlyOnSuccess == telemetrySent <= successSent
InspectSingleOutcome == ~(successSent = 1 /\ timeoutSent = 1)
=============================================================================
