---------------------------- MODULE SkydiveInspect ----------------------------
(***************************************************************************)
(* computer.inspect FSM (reference machine).                                *)
(*  - ready (fresh context) creates a pending inspection with a 3 s deadline *)
(*    and emits no result yet;                                              *)
(*  - computer.inspect.started targets the oldest pending entry; callback   *)
(*    false/exception leaves it pending until timeout; callback true arms   *)
(*    the 0.35 s success timer (here one 0.5 s tick);                       *)
(*  - success timer before deadline => succeeded + command telemetry;       *)
(*    deadline first => failed/inspection_timeout, no telemetry;            *)
(*  - close suppresses result/telemetry output but timers still clean up;   *)
(*  - a started event whose timestamp predates the pending command's        *)
(*    capture timestamp is stale and ignored (current client_core lacks    *)
(*    this correlation; see *_actual_client_core in tla_model_check.py).    *)
(***************************************************************************)
EXTENDS Naturals, Sequences, TLC

InspectIds == {"i1", "i2"}
Statuses == {"none", "waiting", "armed", "doneSuccess", "doneTimeout"}
TSVals == 0..1
MaxNow == 8

VARIABLES closed, now, status, cmdTs, deadline, successAt, queue,
          success, timeout, telemetry, armed,
          staleResolved, ignoredStale, failedStartSeen, resultAfterClose

vars == <<closed, now, status, cmdTs, deadline, successAt, queue,
          success, timeout, telemetry, armed,
          staleResolved, ignoredStale, failedStartSeen, resultAfterClose>>

InQueue(cid) == \E i \in 1..Len(queue) : queue[i] = cid

TypeOK ==
  /\ closed \in BOOLEAN
  /\ now \in 0..MaxNow
  /\ status \in [InspectIds -> Statuses]
  /\ cmdTs \in [InspectIds -> TSVals]
  /\ deadline \in [InspectIds -> (0..MaxNow)]
  /\ successAt \in [InspectIds -> (0..MaxNow)]
  /\ Len(queue) <= 2
  /\ \A i \in 1..Len(queue) : queue[i] \in InspectIds
  /\ success \subseteq InspectIds
  /\ timeout \subseteq InspectIds
  /\ telemetry \subseteq InspectIds
  /\ armed \subseteq InspectIds
  /\ staleResolved \in BOOLEAN
  /\ ignoredStale \in BOOLEAN
  /\ failedStartSeen \in BOOLEAN
  /\ resultAfterClose \in BOOLEAN

Init ==
  /\ closed = FALSE
  /\ now = 0
  /\ status = [i \in InspectIds |-> "none"]
  /\ cmdTs = [i \in InspectIds |-> 0]
  /\ deadline = [i \in InspectIds |-> 0]
  /\ successAt = [i \in InspectIds |-> 0]
  /\ queue = <<>>
  /\ success = {}
  /\ timeout = {}
  /\ telemetry = {}
  /\ armed = {}
  /\ staleResolved = FALSE
  /\ ignoredStale = FALSE
  /\ failedStartSeen = FALSE
  /\ resultAfterClose = FALSE

Close ==
  /\ ~closed
  /\ closed' = TRUE
  /\ UNCHANGED <<now, status, cmdTs, deadline, successAt, queue, success,
                timeout, telemetry, armed, staleResolved, ignoredStale,
                failedStartSeen, resultAfterClose>>

Ready(cid, ts) ==
  /\ cid \in InspectIds
  /\ ts \in TSVals
  /\ ~closed
  /\ now <= 1
  /\ status[cid] = "none"
  /\ Len(queue) < 2
  /\ status' = [status EXCEPT ![cid] = "waiting"]
  /\ cmdTs' = [cmdTs EXCEPT ![cid] = ts]
  /\ deadline' = [deadline EXCEPT ![cid] = now + 6]
  /\ successAt' = [successAt EXCEPT ![cid] = 0]
  /\ queue' = Append(queue, cid)
  /\ UNCHANGED <<closed, now, success, timeout, telemetry, armed,
                staleResolved, ignoredStale, failedStartSeen, resultAfterClose>>

(* Time advances only when no timer is due at the current instant, so due    *)
(* timers must fire before the clock moves past them.                       *)
Tick ==
  /\ now < MaxNow
  /\ \A cid \in InspectIds :
       ~(status[cid] \in {"waiting", "armed"} /\ deadline[cid] <= now)
  /\ \A cid \in InspectIds :
       ~(status[cid] = "armed" /\ successAt[cid] <= now)
  /\ now' = now + 1
  /\ UNCHANGED <<closed, status, cmdTs, deadline, successAt, queue, success,
                timeout, telemetry, armed, staleResolved, ignoredStale,
                failedStartSeen, resultAfterClose>>

FireTimeout(cid) ==
  /\ cid \in InspectIds
  /\ status[cid] \in {"waiting", "armed"}
  /\ now >= deadline[cid]
  /\ status' = [status EXCEPT ![cid] = "doneTimeout"]
  /\ queue' = SelectSeq(queue, LAMBDA x: x # cid)
  /\ timeout' = IF ~closed THEN timeout \cup {cid} ELSE timeout
  /\ UNCHANGED <<closed, now, cmdTs, deadline, successAt, success, telemetry,
                armed, staleResolved, ignoredStale, failedStartSeen, resultAfterClose>>

FireSuccess(cid) ==
  /\ cid \in InspectIds
  /\ status[cid] = "armed"
  /\ now >= successAt[cid]
  /\ now < deadline[cid]
  /\ status' = [status EXCEPT ![cid] = "doneSuccess"]
  /\ queue' = SelectSeq(queue, LAMBDA x: x # cid)
  /\ success' = IF ~closed THEN success \cup {cid} ELSE success
  /\ telemetry' = IF ~closed THEN telemetry \cup {cid} ELSE telemetry
  /\ UNCHANGED <<closed, now, cmdTs, deadline, successAt, timeout, armed,
                staleResolved, ignoredStale, failedStartSeen, resultAfterClose>>

(* callback on_inspect_started returned true; fresh timestamp *)
StartedFresh(t) ==
  /\ t \in TSVals
  /\ Len(queue) > 0
  /\ status[queue[1]] = "waiting"
  /\ t >= cmdTs[queue[1]]
  /\ status' = [status EXCEPT ![queue[1]] = "armed"]
  /\ successAt' = [successAt EXCEPT ![queue[1]] = now + 1]
  /\ armed' = armed \cup {queue[1]}
  /\ UNCHANGED <<closed, now, cmdTs, deadline, queue, success, timeout,
                telemetry, staleResolved, ignoredStale, failedStartSeen, resultAfterClose>>

(* late inspect.started whose timestamp predates the pending command: ignore *)
StartedStaleIgnored(t) ==
  /\ t \in TSVals
  /\ Len(queue) > 0
  /\ status[queue[1]] = "waiting"
  /\ t < cmdTs[queue[1]]
  /\ ~ignoredStale
  /\ ignoredStale' = TRUE
  /\ UNCHANGED <<closed, now, status, cmdTs, deadline, successAt, queue,
                success, timeout, telemetry, armed, staleResolved,
                failedStartSeen, resultAfterClose>>

(* callback returned false or raised: pending remains waiting until timeout *)
StartedNoCapture ==
  /\ Len(queue) > 0
  /\ status[queue[1]] = "waiting"
  /\ ~failedStartSeen
  /\ failedStartSeen' = TRUE
  /\ UNCHANGED <<closed, now, status, cmdTs, deadline, successAt, queue,
                success, timeout, telemetry, armed, staleResolved,
                ignoredStale, resultAfterClose>>

Stutter == UNCHANGED vars

Next ==
  \/ Close
  \/ \E cid \in InspectIds, ts \in TSVals : Ready(cid, ts)
  \/ Tick
  \/ \E cid \in InspectIds : FireTimeout(cid)
  \/ \E cid \in InspectIds : FireSuccess(cid)
  \/ \E t \in TSVals : StartedFresh(t)
  \/ \E t \in TSVals : StartedStaleIgnored(t)
  \/ StartedNoCapture
  \/ Stutter

Spec == Init /\ [][Next]_vars

(***************************************************************************)
(* Safety / bounded-liveness invariants                                     *)
(***************************************************************************)
SuccessOnlyAfterCaptureArmed == success \subseteq armed
NoDuplicateResultPerInspection == success \cap timeout = {}
TelemetryOnlyOnSuccess == telemetry \subseteq success
PendingClearedOnResult ==
  \A cid \in InspectIds : (cid \in success \cup timeout) => ~InQueue(cid)
AllPendingResolvedByMaxTime == (now = MaxNow) => (Len(queue) = 0)
StatusQueueConsistent ==
  \A cid \in InspectIds :
    (status[cid] \in {"waiting", "armed"}) <=> InQueue(cid)
StaleStartedDoesNotResolvePending == ~staleResolved
NoResultSentAfterClose == ~resultAfterClose
=============================================================================
