# A01 attack timing across SourceTV and POV

December 3, 2026. This offline checkpoint tests whether a captured attack can be associated with the selected kill. It includes fresh Toolkit exports of the same `koth_product_final` match from a local recorder and public SourceTV. [Public SourceTV demo 1540100](https://api.demos.tf/demos/1540100)

## Matching the captures

The packaged Windows `export_all.exe` from build `f4fb06b` decoded both recordings. The manifests classified them as local POV and SourceTV. The pairing used a shared map and a fingerprint of stable attacker and victim IDs, weapon name and ID, custom kill, critical type, damage bits, victim entity index and inflictor entity index. Within that fingerprint, a pair had to be unique in both directions and within six recorded server ticks. The tolerance came from 75 simpler fingerprints that occurred once in each capture, using stable attacker and victim IDs, weapon name and ID, and custom kill. Their recorded SourceTV packet ticks ranged from equal to six ticks earlier than POV. These are packet timestamps and can differ for the same event.

The join yielded 407 credited deaths, including 141 with equal packet ticks and 24 credited to the local recorder. The six-tick tolerance applies to identifying equivalent deaths across recordings. Cue matching uses each recording's own death packet. The comparison includes all successfully paired deaths, without a movement or live-round filter. The POV recording, its export and its match keys stay local.

## Cues in the 407 paired deaths

| Cue | POV | SourceTV | Both |
| --- | ---: | ---: | ---: |
| Unique same-packet lethal hurt for the same attacker, victim and weapon | 308 | 308 | 308 |
| Same-packet hitscan firing cue with matching lethal hurt | 63 | 160 | 63 |
| Projectile visible at the inflictor index when the death message arrived | 28 | 115 | 28 |
| Explicit full projectile launcher handle matched the attacker's recent inventory | 23 | 100 | 23 |
| One same-packet sticky detonation event for the credited attacker | 0 | 10 | 0 |
| One exported explosion effect with the death's weapon ID and definition | 13 | 70 | 13 |

The hitscan cue requires a unique undelayed `DT_TEFireBullets` effect with explicit shooter and weapon fields, the player as the reported inflictor, and one matching hurt with zero health or less. Multiple bullet effects, missing fields or an undecoded temporary-entity message make that packet ambiguous for this check. The cue connects the firing effect, damage and death at packet-level resolution. Of the 141 equal-tick pairs, the cue appeared in 62 POV and 68 SourceTV cases, including 62 in both. The overall counts measure this same-packet rule. A wider association window would need separate validation. [Valve TF2 fire-effects code](https://github.com/ValveSoftware/source-sdk-2013/blob/master/src/game/shared/tf/tf_fx_shared.cpp), [Source SDK bullet-effect sender](https://github.com/ValveSoftware/source-sdk-2013/blob/master/src/game/server/sdk/te_firebullets.cpp)

All 28 projectile observations shared by both captures agreed on class and network serial. The POV observed their entries 1–26 server ticks later than SourceTV, approximately 15–390 ms on this match. This includes later entries in the equal-death-tick subset. Entry denotes the start of a visible lifetime in that capture. The actual launch tick remains unresolved.

The recorder's 24 paired deaths were 19 remote-sticky, four Iron Bomber and one credited `world` death. The probe observed an inflictor projectile with both the launcher and thrower matching the recorder on 5 POV and 23 SourceTV deaths. For five of the recorder's sticky deaths, SourceTV had both an observed projectile and one same-packet detonation event for the recorder. The event identifies an actor. Tying that activation to a particular bomb still requires causal evidence. The same-packet weapon-matched explosion count similarly leaves actor and projectile identity open. This recorder sample contains no hitscan kills. All 63 POV hitscan cues in the match came from other players.

## Earlier unpaired fixtures

The four earlier selections contained 12 deaths each. The two public SourceTV selections yielded four and three hitscan firing cues. The local POV selections came from Demoman recordings and had no hitscan cues. All six event streams, including the matched pair, lacked `weapon_fire`. The temporary-entity bullet effect is a separate raw-packet observation. POV input commands record intent and require independent evidence for an actual shot or bomb detonation.

## Reproduction and next step

Run the audit on an existing export and a JSON array of unique death event keys. Each key has `packet_sequence` and `event_index_in_packet` from that export. Use each capture's own keys when comparing a paired kill.

```text
python tools/probe_attack_anchor.py <export-directory> <targets.json>
```

The audit reports the packet observations independently. Player identity requires a recent completed state sample within six ticks and the same raw visibility interval and round through the death message. Projectile observations reset on entry, exit, removal, round start or rewind. An absent explicit property stays unknown. A launcher match checks the complete observed handle against the sampled inventory. It supports association and leaves firing time open.

The SourceTV hitscan cases can serve as held-out packet-level timing anchors for A01. A matched demo with recorder-side hitscan kills would test whether the cue also works for attacks fired by the POV recorder. Projectile launch and causal sticky activation need independent labels before they can support a shot-anchored movement rule.

Three focused audit tests cover ambiguous temporary entities, reused player and projectile slots, unrecognized raw game events and round reset. The wider Python suite reproduced the known Windows cleanup error in `test_optional_values_remain_distinct_and_typed`.
