#!/usr/bin/env python3
# Copyright 2026 the Mentat authors
#
# Licensed under the Apache License, Version 2.0 (the "License"); you may not use
# this file except in compliance with the License. You may obtain a copy of the
# License at http://www.apache.org/licenses/LICENSE-2.0
# Unless required by applicable law or agreed to in writing, software distributed
# under the License is distributed on an "AS IS" BASIS, WITHOUT WARRANTIES OR
# CONDITIONS OF ANY KIND, either express or implied. See the License for the
# specific language governing permissions and limitations under the License.

"""Generate the Port Wren mystery: schema.edn, data/*.edn and load.script.

    python3 gen.py [OUT_DIR]     (default: this directory)

Deterministic: the same output on every run. The story characters are fixed;
the crowd around them is drawn from a seeded random generator. Every name is
invented. SPOILERS below.
"""

import os
import random
import sys

SEED = 20260815
rng = random.Random(SEED)

# ---------------------------------------------------------------- vocabulary

FIRST = """Aino Bram Cato Dagny Eino Fenna Gorm Hedda Ivo Jalla Kasper Liv Magnus Nelle
Odd Petra Quill Runa Sten Tove Ulf Vera Wilma Yrsa Zeno Alva Birk Cilla Dorrit Elof
Frida Gunnar Hjalmar Inka Jesper Kaja Leif Maren Nils Oda Pelle Ragna Sindre Tilde
Uno Valdis Wenche Agot Bjarne Corin Disa Erland Freya Greta Halvar Isolde Joakim
Klara Lukas Mira Njal Ottilie""".split()

LAST = """Aasen Berglund Crane Dunmore Eckhoff Falk Grieve Hallow Iversen Juhl Kestrel
Lindgren Marrow Nesbit Orme Pask Quarry Rook Strand Tarrant Ulvaeus Vane Wick
Yarrow Ashby Brink Colter Dray Elling Fenwick Gale Holm Ingle Jarvis Knot Lund
Moss Nygaard Oakes Pryce Reeve Sallow Thorne Uddal Voss Whitlock""".split()

HAIR = ["black", "brown", "blond", "grey", "red", "white", "auburn"]
HAIR_WEIGHTS = [20, 30, 18, 14, 8, 6, 4]
STREETS = ["Harbour Row", "Netmaker Lane", "Gull Street", "Tide Road", "Chapel Hill",
           "Ropewalk", "Saltpan Lane", "Beacon Terrace", "Kelp Yard", "Old Quay"]
COLOURS = ["teal", "grey", "white", "black", "red", "blue", "green", "silver"]
BODIES = ["hatchback", "estate", "saloon", "van", "pickup"]
MAKES = ["Brisa", "Corvo", "Halden", "Mistral", "Ostra", "Pelagic", "Skerry"]
DOORS = ["main", "east-service", "archive", "loading-bay"]
ORGS = {
    "museum": "Port Wren Maritime Museum",
    "ferry": "Wren Sound Ferries",
    "harbour": "Port Wren Harbour Board",
    "market": "Quayside Fish Market",
    "bakery": "Gull Street Bakery",
    "school": "Port Wren School",
    "clinic": "Harbour Clinic",
    "boatyard": "Strand Boatyard",
    "inn": "The Lantern Inn",
}

# ---------------------------------------------------------------- the story cast

# key: (name, born, hair, street, house, org, role)
CAST = {
    "edda": ("Edda Moraes", 1968, "grey", "Beacon Terrace", 3, "museum", "curator"),
    "jory": ("Jory Pell", 1999, "black", "Gull Street", 41, "museum", "archive assistant"),
    "ines": ("Ines Varga", 1984, "brown", "Tide Road", 7, "museum", "night guard"),
    "henrik": ("Henrik Dahl", 1979, "blond", "Ropewalk", 12, "museum", "records clerk"),
    "bo": ("Bo Lindqvist", 1971, "white", "Kelp Yard", 5, "museum", "cleaner"),
    "wim": ("Wim Hollander", 1990, "blond", "Netmaker Lane", 22, "museum", "conservator"),
    "sacha": ("Sacha Brennan", 1987, "red", "Old Quay", 9, "museum", "education officer"),
    "thea": ("Thea Okonjo", 1995, "black", "Chapel Hill", 16, "museum", "exhibitions technician"),
    "rosalind": ("Rosalind Keel", 1983, "red", "Ropewalk", 12, "boatyard", "rigger"),
    "lotte": ("Lotte Varn", 1992, "red", "Saltpan Lane", 30, "inn", "bar manager"),
    "oskar": ("Oskar Fenn", 1975, "brown", "Harbour Row", 2, "ferry", "deckhand"),
    "pim": ("Pim Sorensen", 2001, "auburn", "Tide Road", 19, "museum", "front desk"),
}

# Story vehicles: (owner key, plate, colour, body, make)
CAST_VEHICLES = [
    ("rosalind", "PW-714", "teal", "hatchback", "Skerry"),
    ("lotte", "PW-781", "teal", "hatchback", "Ostra"),
    ("sacha", "PW-703", "grey", "estate", "Halden"),
    ("thea", "PW-322", "teal", "hatchback", "Brisa"),
    ("edda", "PW-118", "silver", "saloon", "Mistral"),
    ("henrik", "PW-540", "black", "van", "Corvo"),
]

# Museum badges of the cast.
CAST_BADGES = {"edda": "B-102", "jory": "B-117", "henrik": "B-130", "bo": "B-150",
               "wim": "B-121", "sacha": "B-124", "thea": "B-127", "ines": "B-201",
               "pim": "B-133"}

# The loan book entries for B-117: (from, to, date). Before the theft: Jory ->
# Wim -> Sacha -> Thea -> Rosalind. After: Rosalind -> Pim -> Lotte.
B117_LOANS = [
    ("jory", "wim", 20260811),
    ("wim", "sacha", 20260812),
    ("sacha", "thea", 20260813),
    ("thea", "rosalind", 20260814),
    ("rosalind", "pim", 20260816),
    ("pim", "lotte", 20260817),
]

# ---------------------------------------------------------------- EDN helpers


def s(x):
    return '"' + x.replace("\\", "\\\\").replace('"', '\\"').replace("\n", "\\n") + '"'


def tx_instant(iso):
    return f'[:db/add "datomic.tx" :db/txInstant #inst "{iso}"]'


def ref(pid):
    return f'(lookup-ref :person/id "{pid}")'


# ---------------------------------------------------------------- build


def build():
    people = {}  # key -> dict
    used_names = {c[0] for c in CAST.values()}
    for i, (key, (name, born, hair, street, house, org, role)) in enumerate(CAST.items()):
        people[key] = dict(id=f"P-{100 + i:04d}", name=name, born=born, hair=hair,
                           street=street, house=house, org=org, role=role)
    crowd = []
    n = 0
    while len(crowd) < 320:
        name = f"{rng.choice(FIRST)} {rng.choice(LAST)}"
        if name in used_names:
            continue
        used_names.add(name)
        n += 1
        org = rng.choice(list(ORGS) + [None, None])
        p = dict(id=f"P-{1000 + n:04d}", name=name, born=rng.randint(1940, 2008),
                 hair=rng.choices(HAIR, HAIR_WEIGHTS)[0], street=rng.choice(STREETS),
                 house=rng.randint(1, 60), org=org,
                 role=rng.choice(["clerk", "porter", "guide", "volunteer", "assistant"])
                 if org == "museum" else None)
        if (p["street"], p["house"]) == ("Ropewalk", 12):
            p["house"] = 13  # nobody else lives with the thief
        crowd.append(p)
        people[f"c{n}"] = p

    # Vehicles: the cast's, then about half the crowd. Plates are unique.
    vehicles = []
    plates = {v[1] for v in CAST_VEHICLES}
    for owner, plate, colour, body, make in CAST_VEHICLES:
        vehicles.append(dict(plate=plate, owner=people[owner]["id"], colour=colour, body=body, make=make))
    herrings = 0
    for p in crowd:
        if rng.random() < 0.5:
            continue
        colour, body = rng.choice(COLOURS), rng.choice(BODIES)
        prefix, lo, hi = "PW-", 100, 999
        # Red herrings: some red-haired townspeople drive teal hatchbacks on PW-7 plates.
        if p["hair"] == "red" and herrings < 4:
            herrings += 1
            colour, body = "teal", "hatchback"
            prefix, lo, hi = "PW-7", 10, 99
        while True:
            plate = f"{prefix}{rng.randint(lo, hi)}"
            if plate not in plates:
                break
        plates.add(plate)
        vehicles.append(dict(plate=plate, owner=p["id"], colour=colour, body=body, make=rng.choice(MAKES)))

    # Badges: the cast's, plus the crowd's museum staff.
    badges = {people[k]["id"]: code for k, code in CAST_BADGES.items()}
    nxt = 160
    for p in crowd:
        if p["org"] == "museum":
            badges[p["id"]] = f"B-{nxt}"
            nxt += 1

    # Access log, 10-16 August: daytime swipes by staff on duty, and the
    # guard's rounds at night. Edda is away from the 13th.
    access = []
    holder_of = {code: pid for pid, code in badges.items()}
    for day in range(20260810, 20260817):
        for code in sorted(badges.values()):
            pid = holder_of[code]
            if code == "B-201":
                continue
            if pid == people["edda"]["id"] and day > 20260812:
                continue
            if code == "B-117" and day > 20260810:
                continue  # Jory lent it out on the 11th; its later day use is below
            for _ in range(rng.randint(0, 3)):
                access.append((code, rng.choice(DOORS), day, rng.randint(7, 18) * 100 + rng.randint(0, 59)))
        for hhmm in (2200, 2230, 2300, 2330):
            access.append(("B-201", "east-service", day, hhmm))
    # B-117 by day, in its borrowers' hands.
    for day, door, t in [(20260811, "archive", 1012), (20260812, "main", 905),
                         (20260813, "loading-bay", 1440), (20260814, "main", 1120)]:
        access.append(("B-117", door, day, t))
    # The night of the 15th.
    access.append(("B-117", "east-service", 20260815, 2214))
    access.append(("B-150", "main", 20260815, 2209))
    access.append(("B-133", "main", 20260815, 2141))
    access.sort(key=lambda a: (a[2], a[3], a[0]))

    # The loan book: B-117's trail, plus everyday loans of other badges.
    loans = [("B-117", people[a]["id"], people[b]["id"], d) for a, b, d in B117_LOANS]
    staff_ids = sorted(badges)
    everyone = [p["id"] for p in people.values()]
    for _ in range(45):
        frm = rng.choice(staff_ids)
        code = badges[frm]
        if code in ("B-117", "B-201"):
            continue
        to = rng.choice(everyone)
        if to == frm or to == people["rosalind"]["id"]:
            continue
        loans.append((code, frm, to, rng.randint(20260801, 20260820)))
    loans.sort(key=lambda l: (l[3], l[0]))

    return people, vehicles, badges, access, loans


REPORT_KINDS = ["theft", "vandalism", "noise", "lost-property", "trespass"]
PLACES = ["Ferry Terminal", "Quayside Fish Market", "The Lantern Inn", "Old Quay",
          "Strand Boatyard", "Port Wren School", "Beacon Terrace", "Harbour Row car park"]
SUMMARIES = {
    "theft": ["A bicycle was taken from the rack.", "Lobster pots missing from a moored boat.",
              "A cash tin was taken from behind the counter.", "Two outboard fuel cans gone."],
    "vandalism": ["Paint on the harbour wall.", "A window was broken overnight.",
                  "Festival lanterns were torn down."],
    "noise": ["Music past midnight.", "Shouting on the quay.", "A ship's horn sounded repeatedly."],
    "lost-property": ["A child's red coat handed in.", "A set of keys found on the slipway.",
                      "A wallet found under a bench."],
    "trespass": ["Someone was seen on a moored yacht.", "Gate to the boatyard left open; tools moved."],
}
STATEMENT_LINES = ["I didn't see anything unusual.", "I heard it but didn't look outside.",
                   "It was like that when I arrived.", "I saw two people walking towards the ferry.",
                   "There was a lot of noise from the festival all evening.",
                   "My neighbour mentioned it the next morning."]


def reports(people):
    crowd = [p for k, p in people.items() if k.startswith("c")]
    out = []
    for i in range(36):
        day = rng.randint(20260801, 20260820)
        kind = rng.choice(REPORT_KINDS)
        out.append(dict(id=f"R-{day % 10000:04d}-{i:02d}", date=day, kind=kind,
                        place=rng.choice(PLACES), summary=rng.choice(SUMMARIES[kind]),
                        statements=[(rng.choice(crowd)["id"], rng.choice(STATEMENT_LINES))
                                    for _ in range(rng.randint(0, 2))]))
    # The same morning: another theft, somewhere else.
    out.append(dict(id="R-0816-90", date=20260816, kind="theft", place="Ferry Terminal",
                    summary="A bicycle was taken from the rack during the festival.",
                    statements=[(people["oskar"]["id"], "The rack was full when my shift started at 18:00.")]))
    out.append(dict(
        id="R-0816-91", date=20260816, kind="theft", place="Port Wren Maritime Museum",
        summary=("The Wren Astrolabe (brass, 1771) is missing from its case in Gallery 2. "
                 "The curator, Edda Moraes, found the case open at 07:10. She says she has "
                 "been away since the 12th and has not used her badge since. Statements "
                 "from two witnesses are filed with this report."),
        statements=[
            (people["ines"]["id"],
             "My rounds badge the east service door every half hour from 22:00. Between my "
             "22:00 and 22:30 rounds that door chirped once: someone let themselves in with a "
             "staff badge. I was on the other side of the building and only saw a figure "
             "going out towards the car park."),
            (people["oskar"]["id"],
             "From the 22:40 ferry I saw someone with red hair put a long case into a teal "
             "hatchback in the museum car park. Its plate started PW-7, I'm sure of that much."),
        ]))
    out.sort(key=lambda r: (r["date"], r["id"]))
    return out


SCHEMA = [
    (":person/id", "string", "one", "identity", "A resident's registry number."),
    (":person/name", "string", "one", None, "Full name."),
    (":person/born", "long", "one", None, "Year of birth."),
    (":person/hair", "keyword", "one", None, "Hair colour, e.g. :hair/red."),
    (":person/street", "string", "one", None, "Street of residence."),
    (":person/house", "long", "one", None, "House number."),
    (":person/employer", "ref", "one", None, "The :org the person works for."),
    (":person/role", "string", "one", None, "Job title."),
    (":org/name", "string", "one", "identity", "Organisation name."),
    (":vehicle/plate", "string", "one", "identity", "Number plate."),
    (":vehicle/owner", "ref", "one", None, "Registered keeper (a person)."),
    (":vehicle/colour", "keyword", "one", None, "e.g. :colour/teal."),
    (":vehicle/body", "keyword", "one", None, "e.g. :body/hatchback."),
    (":vehicle/make", "string", "one", None, "Manufacturer."),
    (":badge/code", "string", "one", "identity", "Museum staff badge, e.g. \"B-101\"."),
    (":badge/holder", "ref", "one", None, "The person the badge is registered to."),
    (":access/badge", "ref", "one", None, "The badge swiped."),
    (":access/door", "keyword", "one", None, "e.g. :door/main."),
    (":access/date", "long", "one", None, "Date as YYYYMMDD."),
    (":access/time", "long", "one", None, "Time as HHMM, 24-hour."),
    (":loan/badge", "ref", "one", None, "A badge lent out (the museum's loan book)."),
    (":loan/from", "ref", "one", None, "Lender."),
    (":loan/to", "ref", "one", None, "Borrower."),
    (":loan/date", "long", "one", None, "Date as YYYYMMDD."),
    (":report/id", "string", "one", "identity", "Harbour police report number."),
    (":report/date", "long", "one", None, "Date reported, as YYYYMMDD."),
    (":report/kind", "keyword", "one", None, "e.g. :kind/theft."),
    (":report/place", "string", "one", None, "Where it happened."),
    (":report/summary", "string", "one", None, "What the officer wrote."),
    (":statement/report", "ref", "one", None, "The report a statement belongs to."),
    (":statement/witness", "ref", "one", None, "Who gave it."),
    (":statement/text", "string", "one", None, "What they said."),
    (":audit/operator", "ref", "one", None, "On a transaction: who made the change."),
    (":audit/note", "string", "one", None, "On a transaction: why."),
]


def write(out_dir):
    people, vehicles, badges, access, loans = build()
    reps = reports(people)
    os.makedirs(os.path.join(out_dir, "data"), exist_ok=True)

    def emit(name, lines):
        with open(os.path.join(out_dir, name), "w", encoding="utf-8") as f:
            f.write("[\n" + "\n".join(lines) + "\n]\n")

    emit("schema.edn", [
        f"{{:db/ident {ident} :db/valueType :db.type/{t} :db/cardinality :db.cardinality/{c}"
        + (f" :db/unique :db.unique/{u} :db/index true" if u else "")
        + f" :db/doc {s(doc)}}}"
        for ident, t, c, u, doc in SCHEMA
    ] + [tx_instant("2026-08-01T09:00:00Z")])

    # Within one transaction, entities refer to each other by tempid (a lookup
    # ref only finds entities from earlier transactions).
    town = [f"{{:db/id {s('org:' + k)} :org/name {s(n)}}}" for k, n in ORGS.items()]
    for p in people.values():
        parts = [f":db/id {s(p['id'])}", f":person/id {s(p['id'])}", f":person/name {s(p['name'])}", f":person/born {p['born']}",
                 f":person/hair :hair/{p['hair']}", f":person/street {s(p['street'])}",
                 f":person/house {p['house']}"]
        if p["org"]:
            parts.append(f":person/employer {s('org:' + p['org'])}")
        if p["role"]:
            parts.append(f":person/role {s(p['role'])}")
        town.append("{" + " ".join(parts) + "}")
    for v in vehicles:
        town.append(f"{{:vehicle/plate {s(v['plate'])} :vehicle/owner {s(v['owner'])} "
                    f":vehicle/colour :colour/{v['colour']} :vehicle/body :body/{v['body']} "
                    f":vehicle/make {s(v['make'])}}}")
    town.append(tx_instant("2026-08-01T09:30:00Z"))
    emit("data/1-town.edn", town)

    museum = [f"{{:db/id {s(code)} :badge/code {s(code)} :badge/holder {ref(pid)}}}" for pid, code in sorted(badges.items(), key=lambda x: x[1])]
    for code, door, day, hhmm in access:
        museum.append(f"{{:access/badge {s(code)} :access/door :door/{door} "
                      f":access/date {day} :access/time {hhmm}}}")
    for code, frm, to, day in loans:
        museum.append(f"{{:loan/badge {s(code)} :loan/from {ref(frm)} "
                      f":loan/to {ref(to)} :loan/date {day}}}")
    museum.append(tx_instant("2026-08-15T23:59:00Z"))
    emit("data/2-museum.edn", museum)

    # Overnight, the badge register is "corrected": B-117 now looks like Edda's.
    emit("data/3-register.edn", [
        f'[:db/add (lookup-ref :badge/code "B-117") :badge/holder {ref(people["edda"]["id"])}]',
        f'[:db/add "datomic.tx" :audit/operator {ref(people["henrik"]["id"])}]',
        '[:db/add "datomic.tx" :audit/note "register correction: B-117 reissued to curator"]',
        tx_instant("2026-08-16T03:12:00Z"),
    ])

    police = []
    for r in reps:
        police.append(f"{{:db/id {s(r['id'])} :report/id {s(r['id'])} :report/date {r['date']} "
                      f":report/kind :kind/{r['kind']} :report/place {s(r['place'])} "
                      f":report/summary {s(r['summary'])}}}")
        for pid, text in r["statements"]:
            police.append(f"{{:statement/report {s(r['id'])} :statement/witness {ref(pid)} "
                          f":statement/text {s(text)}}}")
    police.append(tx_instant("2026-08-16T08:30:00Z"))
    emit("data/4-reports.edn", police)

    with open(os.path.join(out_dir, "load.script"), "w", encoding="utf-8") as f:
        f.write(".i schema.edn\n.i data/1-town.edn\n.i data/2-museum.edn\n"
                ".i data/3-register.edn\n.i data/4-reports.edn\n")


if __name__ == "__main__":
    write(sys.argv[1] if len(sys.argv) > 1 else os.path.dirname(os.path.abspath(__file__)))
