---------------------------- MODULE SkydiveSession ----------------------------
(***************************************************************************)
(* Session lifecycle / pending inputs / close handshake / history binary    *)
(* sends, mirroring client/client_core.py as a REFERENCE machine  *)
(* (all sends after close are guarded; pending is tracked only for sent      *)
(* submissions).  tools/tla_model_check.py has the same models plus an       *)
(* *_actual_client_core variant exposing the current implementation's       *)
(* counterexamples (binary after close, pending leak after close, command    *)
(* execution after close, close_reason overwrite).                          *)
(***************************************************************************)
EXTENDS Naturals, TLC

Ids == {"i1", "i2"}
CloseReasons == {"none", "client_closed", "expired", "protocol_error",
                 "server_closed", "input_receipt"}

VARIABLES closed, serverClosed, closeSent, closeReason, localInitiated,
          sessionCreated, startupCount, startupPending, expectedSeq,
          sentInputs, pendingInputs, matchedInputs,
          binaryAfterClose, binarySent, executedAfterClose

vars == <<closed, serverClosed, closeSent, closeReason, localInitiated,
          sessionCreated, startupCount, startupPending, expectedSeq,
          sentInputs, pendingInputs, matchedInputs,
          binaryAfterClose, binarySent, executedAfterClose>>

TypeOK ==
  /\ closed \in BOOLEAN
  /\ serverClosed \in BOOLEAN
  /\ closeSent \in 0..1
  /\ closeReason \in CloseReasons
  /\ localInitiated \in BOOLEAN
  /\ sessionCreated \in BOOLEAN
  /\ startupCount \in 0..1
  /\ startupPending \in BOOLEAN
  /\ expectedSeq \in 1..2
  /\ sentInputs \subseteq Ids
  /\ pendingInputs \subseteq Ids
  /\ matchedInputs \subseteq Ids
  /\ binaryAfterClose \in BOOLEAN
  /\ binarySent \in BOOLEAN
  /\ executedAfterClose \in BOOLEAN

Init ==
  /\ closed = FALSE
  /\ serverClosed = FALSE
  /\ closeSent = 0
  /\ closeReason = "none"
  /\ localInitiated = FALSE
  /\ sessionCreated = FALSE
  /\ startupCount = 0
  /\ startupPending = FALSE
  /\ expectedSeq = 1
  /\ sentInputs = {}
  /\ pendingInputs = {}
  /\ matchedInputs = {}
  /\ binaryAfterClose = FALSE
  /\ binarySent = FALSE
  /\ executedAfterClose = FALSE

(* valid session.created; invalid payloads / duplicates are rejected no-ops *)
ValidSessionCreated ==
  /\ ~sessionCreated
  /\ sessionCreated' = TRUE
  /\ startupPending' = TRUE
  /\ UNCHANGED <<closed, serverClosed, closeSent, closeReason, localInitiated,
                startupCount, expectedSeq, sentInputs, pendingInputs, matchedInputs,
                binaryAfterClose, binarySent, executedAfterClose>>

(* delayed startup telemetry timer; suppressed after close *)
StartupFire ==
  /\ startupPending
  /\ startupPending' = FALSE
  /\ startupCount' = IF ~closed /\ startupCount = 0 THEN 1 ELSE startupCount
  /\ UNCHANGED <<closed, serverClosed, closeSent, closeReason, localInitiated,
                sessionCreated, expectedSeq, sentInputs, pendingInputs, matchedInputs,
                binaryAfterClose, binarySent, executedAfterClose>>

SendInput(id) ==
  /\ id \in Ids
  /\ ~closed
  /\ id \notin sentInputs
  /\ sentInputs' = sentInputs \cup {id}
  /\ pendingInputs' = pendingInputs \cup {id}
  /\ UNCHANGED <<closed, serverClosed, closeSent, closeReason, localInitiated,
                sessionCreated, startupCount, startupPending, expectedSeq,
                matchedInputs, binaryAfterClose, binarySent, executedAfterClose>>

AcceptMatch(id) ==
  /\ id \in pendingInputs
  /\ pendingInputs' = pendingInputs \ {id}
  /\ matchedInputs' = matchedInputs \cup {id}
  /\ UNCHANGED <<closed, serverClosed, closeSent, closeReason, localInitiated,
                sessionCreated, startupCount, startupPending, expectedSeq,
                sentInputs, binaryAfterClose, binarySent, executedAfterClose>>

BadDelivery ==
  /\ ~closed
  /\ closed' = TRUE
  /\ closeReason' = "input_receipt"
  /\ UNCHANGED <<serverClosed, closeSent, localInitiated, sessionCreated,
                startupCount, startupPending, expectedSeq, sentInputs,
                pendingInputs, matchedInputs, binaryAfterClose, binarySent,
                executedAfterClose>>

ValidBatch ==
  /\ ~closed
  /\ expectedSeq < 2
  /\ expectedSeq' = expectedSeq + 1
  /\ UNCHANGED <<closed, serverClosed, closeSent, closeReason, localInitiated,
                sessionCreated, startupCount, startupPending, sentInputs,
                pendingInputs, matchedInputs, binaryAfterClose, binarySent,
                executedAfterClose>>

BadBatch ==
  /\ ~closed
  /\ closed' = TRUE
  /\ closeReason' = "protocol_error"
  /\ UNCHANGED <<serverClosed, closeSent, localInitiated, sessionCreated,
                startupCount, startupPending, expectedSeq, sentInputs,
                pendingInputs, matchedInputs, binaryAfterClose, binarySent,
                executedAfterClose>>

LocalClose ==
  /\ ~closed
  /\ closeSent = 0
  /\ closed' = TRUE
  /\ closeSent' = 1
  /\ closeReason' = "client_closed"
  /\ localInitiated' = TRUE
  /\ UNCHANGED <<serverClosed, sessionCreated, startupCount, startupPending,
                expectedSeq, sentInputs, pendingInputs, matchedInputs,
                binaryAfterClose, binarySent, executedAfterClose>>

ServerClosed(reason) ==
  /\ reason \in {"client_closed", "server_closed", "expired", "protocol_error"}
  /\ ~serverClosed
  /\ serverClosed' = TRUE
  /\ closed' = TRUE
  /\ closeReason' = IF localInitiated THEN "client_closed" ELSE reason
  /\ UNCHANGED <<closeSent, localInitiated, sessionCreated, startupCount,
                startupPending, expectedSeq, sentInputs, pendingInputs,
                matchedInputs, binaryAfterClose, binarySent, executedAfterClose>>

HistoryBinary ==
  /\ ~closed
  /\ ~binarySent
  /\ binarySent' = TRUE
  /\ UNCHANGED <<closed, serverClosed, closeSent, closeReason, localInitiated,
                sessionCreated, startupCount, startupPending, expectedSeq,
                sentInputs, pendingInputs, matchedInputs, binaryAfterClose,
                executedAfterClose>>

Stutter == UNCHANGED vars

Next ==
  \/ ValidSessionCreated
  \/ StartupFire
  \/ \E id \in Ids : SendInput(id)
  \/ \E id \in Ids : AcceptMatch(id)
  \/ BadDelivery
  \/ ValidBatch
  \/ BadBatch
  \/ LocalClose
  \/ \E r \in {"client_closed", "server_closed", "expired", "protocol_error"} :
        ServerClosed(r)
  \/ HistoryBinary
  \/ Stutter

Spec == Init /\ [][Next]_vars

(***************************************************************************)
(* Safety invariants                                                        *)
(***************************************************************************)
NoSendAfterClose == ~binaryAfterClose
PendingSubsetSent == pendingInputs \subseteq sentInputs
PendingConsistent == pendingInputs = sentInputs \ matchedInputs
MatchedSubsetSent == matchedInputs \subseteq sentInputs
NoDuplicateCloseSends == closeSent <= 1
ClientCloseReasonPreserved ==
  (localInitiated /\ serverClosed) => closeReason = "client_closed"
NoCommandsAfterClose == ~executedAfterClose
StartupAtMostOnce == startupCount <= 1
ServerClosedImpliesClosed == serverClosed => closed
LocalCloseInv == localInitiated => (closed /\ closeSent = 1)
=============================================================================
