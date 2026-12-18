---------------------------- MODULE SkydiveMemory -----------------------------
(***************************************************************************)
(* Memory update apply/ack FSM (reference machine).                         *)
(*  - single update: base_revision == state_revision, state_revision'=base+1,*)
(*    ack revision=base+1, update_id echoed, immediate synchronous ack;      *)
(*  - without update_id: applies but sends no ack;                           *)
(*  - chunked: strictly sequential index (0..count-1), one active chunk      *)
(*    stream, payload update_id must equal chunk.update_id, count 1..255;    *)
(*  - ack suppressed after close; update monitor flags capture deviations    *)
(*    found in the actual client (stale base accepted, missing base_revision *)
(*    ack without revision, update apply after close, out-of-order /         *)
(*    interleaved chunks, decoded update_id != chunk.update_id).             *)
(* tools/tla_model_check.py explores the corresponding actual-client model.  *)
(***************************************************************************)
EXTENDS Naturals, TLC

UpdateIds == {"u1", "u2"}
UidVals == {"none", "u1", "u2"}
Bases == 0..2
Revs == 0..3

VARIABLES closed, stateRev, lastUpdateId, nextTaskId,
          needAck, acked, appliedTotal, lastAckRev, lastAckBase,
          lastAckUid, lastAppliedUid,
          chunkActive, chunkUid, chunkCount, chunkNext,
          ackMissingRev, ackRevBad, revDecreased, ackNonMonotonic,
          ackUidMismatch, applyAfterClose, ackAfterClose,
          chunkUidMismatch, chunkNonSeq

vars == <<closed, stateRev, lastUpdateId, nextTaskId,
          needAck, acked, appliedTotal, lastAckRev, lastAckBase,
          lastAckUid, lastAppliedUid,
          chunkActive, chunkUid, chunkCount, chunkNext,
          ackMissingRev, ackRevBad, revDecreased, ackNonMonotonic,
          ackUidMismatch, applyAfterClose, ackAfterClose,
          chunkUidMismatch, chunkNonSeq>>

TypeOK ==
  /\ closed \in BOOLEAN
  /\ stateRev \in Revs
  /\ lastUpdateId \in UidVals
  /\ nextTaskId \in 0..1
  /\ needAck \in 0..2
  /\ acked \in 0..2
  /\ appliedTotal \in 0..2
  /\ lastAckRev \in Revs
  /\ lastAckBase \in Bases
  /\ lastAckUid \in UidVals
  /\ lastAppliedUid \in UidVals
  /\ chunkActive \in BOOLEAN
  /\ chunkUid \in UidVals
  /\ chunkCount \in 0..2
  /\ chunkNext \in 0..2
  /\ ackMissingRev \in BOOLEAN
  /\ ackRevBad \in BOOLEAN
  /\ revDecreased \in BOOLEAN
  /\ ackNonMonotonic \in BOOLEAN
  /\ ackUidMismatch \in BOOLEAN
  /\ applyAfterClose \in BOOLEAN
  /\ ackAfterClose \in BOOLEAN
  /\ chunkUidMismatch \in BOOLEAN
  /\ chunkNonSeq \in BOOLEAN

Init ==
  /\ closed = FALSE
  /\ stateRev = 0
  /\ lastUpdateId = "none"
  /\ nextTaskId = 0
  /\ needAck = 0
  /\ acked = 0
  /\ appliedTotal = 0
  /\ lastAckRev = 0
  /\ lastAckBase = 0
  /\ lastAckUid = "none"
  /\ lastAppliedUid = "none"
  /\ chunkActive = FALSE
  /\ chunkUid = "none"
  /\ chunkCount = 0
  /\ chunkNext = 0
  /\ ackMissingRev = FALSE
  /\ ackRevBad = FALSE
  /\ revDecreased = FALSE
  /\ ackNonMonotonic = FALSE
  /\ ackUidMismatch = FALSE
  /\ applyAfterClose = FALSE
  /\ ackAfterClose = FALSE
  /\ chunkUidMismatch = FALSE
  /\ chunkNonSeq = FALSE

Close ==
  /\ ~closed
  /\ closed' = TRUE
  /\ UNCHANGED <<stateRev, lastUpdateId, nextTaskId, needAck, acked, appliedTotal,
                lastAckRev, lastAckBase, lastAckUid, lastAppliedUid,
                chunkActive, chunkUid, chunkCount, chunkNext,
                ackMissingRev, ackRevBad, revDecreased, ackNonMonotonic,
                ackUidMismatch, applyAfterClose, ackAfterClose,
                chunkUidMismatch, chunkNonSeq>>

(* Single update.  base must equal current stateRev (contiguous chain). *)
ApplySingle(uid, base, hasUid, nextTask) ==
  /\ uid \in UpdateIds
  /\ base \in Bases
  /\ hasUid \in BOOLEAN
  /\ nextTask \in 0..1
  /\ ~closed
  /\ base = stateRev
  /\ appliedTotal < 2
  /\ (hasUid => needAck < 2)
  /\ stateRev' = base + 1
  /\ appliedTotal' = appliedTotal + 1
  /\ nextTaskId' = nextTask
  /\ lastAppliedUid' = IF hasUid THEN uid ELSE "none"
  /\ IF hasUid
       THEN (lastUpdateId' = uid
             /\ needAck' = needAck + 1
             /\ acked' = acked + 1
             /\ lastAckRev' = base + 1
             /\ lastAckBase' = base
             /\ lastAckUid' = uid)
       ELSE (lastUpdateId' = lastUpdateId
             /\ needAck' = needAck
             /\ acked' = acked
             /\ lastAckRev' = lastAckRev
             /\ lastAckBase' = lastAckBase
             /\ lastAckUid' = lastAckUid)
  /\ UNCHANGED <<closed, chunkActive, chunkUid, chunkCount, chunkNext,
                ackMissingRev, ackRevBad, revDecreased, ackNonMonotonic,
                ackUidMismatch, applyAfterClose, ackAfterClose,
                chunkUidMismatch, chunkNonSeq>>

(* count=1 chunk: decoded payload update_id must match chunk.update_id. *)
ChunkSingle(uid, base, nextTask) ==
  /\ uid \in UpdateIds
  /\ base \in Bases
  /\ nextTask \in 0..1
  /\ ~closed
  /\ ~chunkActive
  /\ base = stateRev
  /\ appliedTotal < 2
  /\ needAck < 2
  /\ stateRev' = base + 1
  /\ appliedTotal' = appliedTotal + 1
  /\ nextTaskId' = nextTask
  /\ lastUpdateId' = uid
  /\ lastAppliedUid' = uid
  /\ needAck' = needAck + 1
  /\ acked' = acked + 1
  /\ lastAckRev' = base + 1
  /\ lastAckBase' = base
  /\ lastAckUid' = uid
  /\ UNCHANGED <<closed, chunkActive, chunkUid, chunkCount, chunkNext,
                ackMissingRev, ackRevBad, revDecreased, ackNonMonotonic,
                ackUidMismatch, applyAfterClose, ackAfterClose,
                chunkUidMismatch, chunkNonSeq>>

(* count=2 first chunk: must be index 0; no other active chunk stream. *)
ChunkBegin(uid) ==
  /\ uid \in UpdateIds
  /\ ~closed
  /\ ~chunkActive
  /\ appliedTotal < 2
  /\ needAck < 2
  /\ chunkActive' = TRUE
  /\ chunkUid' = uid
  /\ chunkCount' = 2
  /\ chunkNext' = 1
  /\ UNCHANGED <<closed, stateRev, lastUpdateId, nextTaskId, needAck, acked,
                appliedTotal, lastAckRev, lastAckBase, lastAckUid,
                lastAppliedUid, ackMissingRev, ackRevBad, revDecreased,
                ackNonMonotonic, ackUidMismatch, applyAfterClose,
                ackAfterClose, chunkUidMismatch, chunkNonSeq>>

(* count=2 final chunk: index 1; decoded update_id must equal chunkUid. *)
ChunkFinish(base, nextTask) ==
  /\ base \in Bases
  /\ nextTask \in 0..1
  /\ ~closed
  /\ chunkActive
  /\ chunkCount = 2
  /\ chunkNext = 1
  /\ base = stateRev
  /\ appliedTotal < 2
  /\ needAck < 2
  /\ chunkActive' = FALSE
  /\ chunkUid' = "none"
  /\ chunkCount' = 0
  /\ chunkNext' = 0
  /\ stateRev' = base + 1
  /\ appliedTotal' = appliedTotal + 1
  /\ nextTaskId' = nextTask
  /\ lastUpdateId' = chunkUid
  /\ lastAppliedUid' = chunkUid
  /\ needAck' = needAck + 1
  /\ acked' = acked + 1
  /\ lastAckRev' = base + 1
  /\ lastAckBase' = base
  /\ lastAckUid' = chunkUid
  /\ UNCHANGED <<closed, ackMissingRev, ackRevBad, revDecreased,
                ackNonMonotonic, ackUidMismatch, applyAfterClose,
                ackAfterClose, chunkUidMismatch, chunkNonSeq>>

Stutter == UNCHANGED vars

Next ==
  \/ Close
  \/ \E uid \in UpdateIds, base \in Bases, hasUid \in BOOLEAN,
        nt \in 0..1 : ApplySingle(uid, base, hasUid, nt)
  \/ \E uid \in UpdateIds, base \in Bases, nt \in 0..1 :
        ChunkSingle(uid, base, nt)
  \/ \E uid \in UpdateIds : ChunkBegin(uid)
  \/ \E base \in Bases, nt \in 0..1 : ChunkFinish(base, nt)
  \/ Stutter

Spec == Init /\ [][Next]_vars

(***************************************************************************)
(* Safety invariants                                                        *)
(***************************************************************************)
NoAckAfterClose == ~ackAfterClose
AckOnlyForAppliedUpdate == acked <= needAck
ImmediateAckWhenOpen == closed \/ needAck = acked
AckHasRevision == ~ackMissingRev
AckRevisionBasePlusOne == ~ackRevBad
AckUidMatchesApplied == ~ackUidMismatch
RevisionMonotonic == ~revDecreased /\ ~ackNonMonotonic
ApplyOnlyWhenOpen == ~applyAfterClose
ChunkUidMatchesDecodedPayload == ~chunkUidMismatch
ChunkSequential == ~chunkNonSeq
AckMetadataTracked ==
  (acked > 0) => (lastAckUid = lastUpdateId /\ lastAckRev = lastAckBase + 1)
=============================================================================
