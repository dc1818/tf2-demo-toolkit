"""Generate a local C03 glossary from native report files. Output is HTML on stdout."""
from collections import Counter
from html import escape
import json
from pathlib import Path
import sys

REGISTRY = {}


def register(scope, evidence, **entries):
    for name, meaning in entries.items():
        if name in REGISTRY:
            raise ValueError(name)
        REGISTRY[name] = (scope, meaning, evidence)


register("Kill", "Death event and item attribution. Aliases may share a tag.",
         projectile_kill="The attributed item belongs to a projectile family.",
         melee_kill="A melee elimination outside the special melee categories.",
         backstab="Backstab event. Trickstab style remains unknown.",
         taunt_kill="The custom death marker identifies a taunt.",
         shield_bash_kill="Shield impact recorded as the cause of death.",
         medic_pick="The victim was classified as a Medic.",
         demoman_pick="The victim was classified as a Demoman.",
         streak_10_plus="The recorded streak reached at least ten.",
         rocket_jump_victim="The death event flagged the victim as rocket jumping.",
         random_full_crit="Full critical hit without a recognized exemption. Randomness is inferred.")
for name, label in {
    'rocket':'rocket launcher family','pipe':'grenade launcher family','crossbow':'crossbow',
    'huntsman':'bow','market_gardener':'Market Gardener','axtinguisher':'Axtinguisher',
    'backburner':'Backburner','ambassador':'Ambassador','kunai':'Kunai',
    'eternal_reward':"Your Eternal Reward","tribalman's_shiv":"Tribalman’s Shiv"
}.items():
    register("Kill", "Canonical item from death evidence. No movement subtype implied.",
             **{name: "Item attribution matches the " + label + "."})

register("Kill", "Player state and event timing. Missing samples can limit detection.",
         high_velocity="Attacker met the speed check around the attack. The source of speed is unknown.",
         demoknight="Shield bash or a charge followed by a melee kill.",
         charge_melee_kill="Recent shield charge followed by melee. Ramp contact is unverified.",
         market_garden="Critical Market Gardener hit with the attacker flagged as blast jumping.",
         kritzkrieg_kill="Critical hit supported by Kritzkrieg boost evidence.",
         double_donk="Linked Loose Cannon double donk.",
         sniper_dropshot="Scoped Sniper was airborne and descending during a rifle kill.",
         uber_drop="Medic died with charge ready. This alone cannot establish fault.")
register("Airshot", "Victim movement and projectile evidence. Geometry uses sampled positions.",
         airborne_projectile_kill="Airborne victim and projectile item, with insufficient airshot evidence.",
         confirmed_airshot="Airborne state before impact and eligible projectile evidence.",
         direct_airshot="Airshot with impact proximity classified as direct.",
         long_flight_airshot="Airshot with at least half a second of projectile flight.",
         high_airshot="Airshot style check with at least 128 units of relative height.",
         skyward_airshot="Airshot style check with elevation of at least 35 degrees.",
         extreme_airshot="Airshot with at least 256 units of height and 50 degrees of elevation.")
register("Sequence", "Grouped events for one attacker. The grouping window affects this label.",
         multi_kill="Two or more distinct victims.",
         three_kill="Three or more distinct victims.",
         four_kill_plus="Four or more distinct victims.",
         rapid_sequence="At least two distinct victims within two seconds.",
         double_airshot_sequence="Two or more confirmed airshots in the group.",
         building_to_kill_sequence="The attacker destroyed a building within two seconds before the group.",
         late_round="The group ended within eight seconds of round end.",
         round_clinch="The attacker’s team won within 200 ticks after the group.")
register("Team", "Roster and follow-up evidence. Timing alone cannot prove intent or causation.",
         team_wipe="Distinct victims covered the estimated remaining enemies on a roster of at least four.",
         last_enemy_alive="Only one enemy was estimated alive before the wipe.",
         medic_force="Enemy Medic deployed shortly after recorded pressure.",
         player_count_swing="The sequence erased a deficit of at least two players with a sustained window.",
         sack_uber_recovery="Recent allied losses and enemy charge advantage followed by a swing or Medic pick.",
         sack_uber_medic_equalizer="The recovery sequence included a Medic pick.",
         kills_to_secure_cap="A point capture followed the sequence.",
         capture_denial_followup="The attacker blocked capture within 133 ticks.",
         payload_progress_followup="Payload progress followed the sequence.",
         payload_pusher="The attacker also pushed the payload.")
register("Medic", "Observed healing, protection and follow-up events. A hypothetical death remains uncertain.",
         crossbow_save="Observed damage after a bolt heal supports a possible save.",
         uber_save="Protection timing and threat evidence support a possible rescue.",
         uber_save_recipient_kill="The protected player subsequently made a kill.",
         uber_save_team_objective_followup="The protected team subsequently made objective progress.",
         uber_save_team_round_win_followup="The protected team subsequently won the round.")
register("Bookmark", "Imported demo mark.", bookmark="User-marked moment. Nearby event tags may also appear.")


def render(counts):
    rows = []
    for tag in sorted(set(REGISTRY) | set(counts)):
        scope, meaning, evidence = REGISTRY.get(tag, ("Legacy", "Unrecognized tag.", "Keep the original label for review."))
        cells = (tag, scope, meaning, evidence, str(counts.get(tag, 0)))
        rows.append('<tr>' + ''.join('<td>'+escape(c)+'</td>' for c in cells) + '</tr>')
    return """<!doctype html><html lang="en"><meta charset="utf-8">
<title>TF2 • Candidate tag glossary</title>
<style>body{font:16px/1.5 system-ui;color:#ede8dd;background:#222629;margin:4vw}
h1{margin:8px 0;font-size:2rem}b,td:first-child{color:#ffbb82}input{font:inherit;padding:9px;width:min(95%,410px)}
table{border-collapse:collapse;margin-top:18px;width:100%}th,td{text-align:left;padding:12px;border-bottom:1px solid #51565a;vertical-align:top}
th{position:sticky;top:0;background:#353b40}td:first-child{overflow-wrap:anywhere;font-family:monospace}td:last-child{text-align:right}
tr:hover{background:#32383b}</style>
<b>TF2 DEMO TOOLKIT &nbsp; / &nbsp; OFFLINE REVIEW V1</b><h1>Candidate tag glossary</h1>
<p>Counts show saved candidates carrying each tag. A candidate can have several tags. Zero means the tag was absent from these reports.</p>
<input type="search" aria-label="Search tags" placeholder="Search tags, meanings or evidence">
<table><thead><tr><th>Tag</th><th>Scope</th><th>Meaning</th><th>Evidence and limits</th><th>Count</th></tr></thead>
<tbody>""" + ''.join(rows) + """</tbody></table>
<script>document.querySelector('input').oninput=function(){
for(const row of document.querySelectorAll('tbody tr'))row.hidden=!row.textContent.toLowerCase().includes(this.value.toLowerCase().trim())}</script></html>"""


if __name__ == '__main__':
    counts = Counter()
    for filename in sys.argv[1:]:
        report = json.loads(Path(filename).read_bytes())
        if report['version'] != 'offline-review-v1':
            raise ValueError('unsupported report version')
        for candidate in report['profiles']:
            counts.update(set(candidate['tags']))
    sys.stdout.buffer.write(render(counts).encode('utf-8'))
