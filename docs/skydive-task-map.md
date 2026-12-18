# Skydive on Windows: task map

Status as of 2026-12-17. Core = [skydive-impl-plan-core.md](skydive-impl-plan-core.md) (C*), wiring = [skydive-impl-plan-wire.md](skydive-impl-plan-wire.md) (W*).

```mermaid
flowchart LR
  classDef done fill:#2e7d32,color:#fff,stroke:#1b5e20
  classDef run fill:#f9a825,color:#000,stroke:#f57f17
  classDef ready fill:#1565c0,color:#fff,stroke:#0d47a1
  classDef todo fill:#eceff1,color:#000,stroke:#90a4ae
  classDef gate fill:#6a1b9a,color:#fff,stroke:#4a148c

  subgraph Prototypes
    PT[Transport W1–W4]:::done
    PM[Capture + encode W5–W7]:::done
    PI[Input W10–W12]:::done
    FX[mf.rs + move_input fixes]:::done
  end

  subgraph Core
    C1[C1 skeleton]:::done --> C2[C2 wire codec]:::done
    C1 --> C3[C3 freshness / guard]:::done
    C2 --> C4[C4 schedule + lifecycle]:::done
    C3 --> C4
    C4 --> CS[CS size limits]:::done
    CS --> C5[C5 memory / history]:::done
    CS --> C6[C6 command path]:::done
    C5 --> C7
    C6 --> C7
    C6 --> C8
    C6 --> C9
    C6 --> C10
    C7 --> C11
    C9 --> C11
    C7 --> C12
    C8 --> C12
    C7[C7 golden replay]:::done
    C8[C8 TLA walks]:::done
    C9[C9 metrics]:::done
    C10[C10 spec-table test]:::done
    C11[C11 alloc-free decode: ring + slabs]:::done
    C12[C12 close timing + NACK scopes]:::done
  end

  subgraph "Wiring: group A"
    W2[W2 errors → exit codes]:::done
    W3[W3 fake server in testkit]:::done
    W4[W4 connect timing + live smoke]:::done
    W5[W5 worker crate skeleton]:::done
  end

  CS --> W4
  C5 --> W1[W1 core edge audit]:::done
  C6 --> W1

  subgraph "M2 line"
    W1 --> W6[W6 rings + loop thread]:::done
    W5 --> W6
    W6 --> W7[W7 transport edge]:::done
    W3 --> W7
    W4 --> W7
    W7 --> W8[W8 synthetic video]:::done
    W6 --> W9[W9 job + store threads]:::done
    W6 --> W10[W10 input edge, fake desktop]:::done
    W7 --> W11a[W11a Session library]:::done
    W11a --> W11[W11b worker + portos wifedive CLI]:::done
    W2 --> W11
    W8 --> M2{{W12 M2 gate}}:::done
    W9 --> M2
    W10 --> M2
    W11a --> M2
  end

  subgraph "Wiring: group B"
    W13[W13 media takes session clock]:::done
    W14[W14 mapper: aspect fit]:::done
    W15[W15 display grant]:::done
    W16[W16 droid voice = wifedive]:::done
  end
  W2 --> W15

  subgraph "M3 line"
    M2 --> W17[W17 hooks + input guard]:::done
    C12 --> W17
    W13 --> W18[W18 real capture lane]:::done
    W14 --> W18
    W17 --> W18
    W15 --> W19[W19 real executor + grant]:::done
    W18 --> W19
    W11 --> W20[W20 droid ↔ wifedive call]:::done
    W16 --> W20
    W19 --> M3{{W21 M3 gate: piano, built; owner runs}}:::done
    W20 --> M3
    W20 --> W22[W22 droid input line]:::done
    M3 --> W23[W23 demo: Marketplace scan, built; owner runs]:::done
    W7 --> W24[W24b audio edge + spoken barge-in]:::done
    W24 --> W7b[W7b link receive without timed reads]:::done
    W19 --> W24c[W24c live desktop barge-in, built; owner runs]:::done
    W24 --> W24c
  end

  subgraph "Release line"
    M3 --> W25[W25 config, not magic numbers]:::done
    M3 --> W26[W26 OOBE, Settings, error states]:::done
    W25 --> W27[W27 e2e testability: OOBE, settings, matrix]:::done
    W26 --> W26b[W26b GA4 analytics sender]:::done
    W26b --> W27
    W27 --> W28[W28 private release builds]:::todo
    W23 --> W28
    W24c --> W28
    W7b --> W28
    W28 --> W29{{W29 owner hand testing + fixes}}:::gate
    W29 -. findings .-> W28
  end

  subgraph "W29 findings, 2026-12-17"
    W29 --> F1[F1 fresh store: rev 0, new history per call]:::done
    W29 --> F2[F2 acks from an append-only update log]:::done
    W29 --> F3[F3 refused history: retry without items, then fresh]:::done
    W29 --> F4[F4 reference gaps G3 G6 G7 G10 G11 G12]:::done
    W29 --> F5[F5 UX: one-line boot, settings, tasks window, text submit, mic bars]:::done
    F2 --> F6[F6 latency in the call-end log + large-store ack test]:::done
    F3 --> W28
    F5 --> W28
  end

```

Legend: green done · yellow running · blue ready to start · grey waiting · purple milestone gate.
