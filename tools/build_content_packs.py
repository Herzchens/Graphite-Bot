#!/usr/bin/env python3
"""Builds the Trivia and Guessr content packs from Wikidata (CC0).

Every item is generated from structured facts with its entity ids, so no text is invented and no
runtime model judges answers. Ambiguous facts are rejected: a country with more than one capital,
an element or country missing its label in a language (no cross-language fallback), prompts whose
answer appears in the prompt, aliases that collide with another answer, duplicate prompts.
Difficulty comes from Wikipedia sitelink counts (a popularity proxy): the top 40% of a family is
Easy, the next 35% Normal, 20% Hard and the last 5% Expert, matching the Ambient distribution.

Usage: python tools/build_content_packs.py crates/graphite-content/data/packs
"""
import datetime
import json
import sys
import unicodedata
import urllib.parse
import urllib.request

UA = {"User-Agent": "GraphiteBotContentBuilder/1.0 (open-source discord bot content pipeline)"}
LANGS = ("en", "vi")


def sparql(query):
    url = "https://query.wikidata.org/sparql?format=json&query=" + urllib.parse.quote(query)
    if not url.startswith("https://"):
        raise ValueError("only https endpoints are allowed")
    request = urllib.request.Request(url, headers=UA)  # nosec B310 - https checked above
    with urllib.request.urlopen(request, timeout=120) as response:  # nosec B310
        return json.load(response)["results"]["bindings"]


def val(row, key):
    return row.get(key, {}).get("value")


def norm(text):
    return unicodedata.normalize("NFC", text).strip().casefold()


def tiers(items):
    """Assigns Easy/Normal/Hard/Expert by descending popularity within one family and language."""
    items.sort(key=lambda item: (-item["links"], item["id"]))
    count = len(items)
    for index, item in enumerate(items):
        share = index / count
        item["difficulty"] = (
            "EASY" if share < 0.40 else "NORMAL" if share < 0.75 else "HARD" if share < 0.95 else "EXPERT"
        )


def flag(iso):
    return "".join(chr(0x1F1E6 + ord(ch) - ord("A")) for ch in iso.upper())


COUNTRIES = """
SELECT ?c ?iso ?links
       (SAMPLE(?en) AS ?en) (SAMPLE(?vi) AS ?vi)
       (GROUP_CONCAT(DISTINCT ?capId; separator="|") AS ?caps)
WHERE {
  ?c wdt:P31 wd:Q3624078 ; wdt:P297 ?iso ; wikibase:sitelinks ?links .
  FILTER NOT EXISTS { ?c wdt:P576 ?dissolved }
  ?c rdfs:label ?en FILTER(lang(?en)="en")
  OPTIONAL { ?c rdfs:label ?vi FILTER(lang(?vi)="vi") }
  OPTIONAL { ?c wdt:P36 ?cap . BIND(STRAFTER(STR(?cap), "entity/") AS ?capId) }
} GROUP BY ?c ?iso ?links
"""
LABELS = """
SELECT ?e ?en ?vi WHERE {
  VALUES ?e { %s }
  ?e rdfs:label ?en FILTER(lang(?en)="en")
  OPTIONAL { ?e rdfs:label ?vi FILTER(lang(?vi)="vi") }
}
"""
ELEMENTS = """
SELECT ?e ?links ?sym ?num (SAMPLE(?en) AS ?en) (SAMPLE(?vi) AS ?vi) WHERE {
  ?e wdt:P31 wd:Q11344 ; wdt:P246 ?sym ; wdt:P1086 ?num ; wikibase:sitelinks ?links .
  ?e rdfs:label ?en FILTER(lang(?en)="en")
  OPTIONAL { ?e rdfs:label ?vi FILTER(lang(?vi)="vi") }
} GROUP BY ?e ?links ?sym ?num
"""


def qid(uri):
    return uri.rsplit("/", 1)[-1]


def fetch_countries():
    countries = {}
    for row in sparql(COUNTRIES):
        caps = [c for c in (val(row, "caps") or "").split("|") if c]
        countries[qid(val(row, "c"))] = {
            "iso": val(row, "iso"), "links": int(val(row, "links")),
            "en": val(row, "en"), "vi": val(row, "vi"), "caps": caps,
        }
    return countries


def fetch_labels(entity_ids):
    labels = {}
    for start in range(0, len(entity_ids), 100):
        batch = " ".join("wd:" + c for c in entity_ids[start:start + 100])
        for row in sparql(LABELS % batch):
            labels[qid(val(row, "e"))] = {"en": val(row, "en"), "vi": val(row, "vi")}
    return labels


def fetch_elements(rejected):
    elements = {}
    for row in sparql(ELEMENTS):
        if int(val(row, "num")) > 118:  # hypothetical elements are misleading content
            rejected.append((qid(val(row, "e")), "-", "unconfirmed element"))
            continue
        elements[qid(val(row, "e"))] = {
            "links": int(val(row, "links")), "sym": val(row, "sym"), "num": int(val(row, "num")),
            "en": val(row, "en"), "vi": val(row, "vi")}
    return elements


def item(kind, lang, ident, prompt, answer, links, entities):
    return {"id": f"{kind}-{lang}-{ident}", "family": FAMILIES[kind], "lang": lang,
            "prompt": prompt, "answer": answer, "aliases": [], "links": links,
            "entities": entities}


FAMILIES = {"cap": "GEOGRAPHY_CAPITAL", "flag": "FLAG",
            "elsym": "CHEMISTRY_SYMBOL", "elnum": "CHEMISTRY_NUMBER"}
PROMPTS = {
    "cap": {"en": "What is the capital of {}?", "vi": "Thủ đô của {} là gì?"},
    "elsym": {"en": "Which chemical element has the symbol {}?",
              "vi": "Nguyên tố hoá học nào có ký hiệu {}?"},
    "elnum": {"en": "What is the atomic number of {}?",
              "vi": "Số hiệu nguyên tử của {} là bao nhiêu?"},
}


def capital_items(lang, countries, caps, rejected):
    family = []
    for cid, country in sorted(countries.items()):
        if len(country["caps"]) != 1:
            continue
        name, cap = country[lang], caps.get(country["caps"][0], {}).get(lang)
        if not name or not cap:
            rejected.append((cid, lang, "missing label"))
        elif norm(cap) in norm(name) or norm(name) in norm(cap):
            rejected.append((cid, lang, "answer inside prompt"))
        else:
            family.append(item("cap", lang, cid, PROMPTS["cap"][lang].format(name), cap,
                               country["links"], [cid, country["caps"][0]]))
    tiers(family)
    return family


def flag_items(lang, countries):
    flags = [item("flag", lang, cid, flag(country["iso"]), country[lang], country["links"], [cid])
             for cid, country in sorted(countries.items()) if country[lang]]
    tiers(flags)
    return flags


def element_items(lang, elements, rejected):
    symbols, numbers = [], []
    for eid, element in sorted(elements.items()):
        name = element[lang]
        if not name:
            rejected.append((eid, lang, "missing label"))
            continue
        symbols.append(item("elsym", lang, eid, PROMPTS["elsym"][lang].format(element["sym"]),
                            name, element["links"], [eid]))
        numbers.append(item("elnum", lang, eid, PROMPTS["elnum"][lang].format(name),
                            str(element["num"]), element["links"], [eid]))
    tiers(symbols)
    tiers(numbers)
    return symbols + numbers


def validate(items, label):
    prompts, ids, answers = set(), set(), set()
    for entry in items:
        assert entry["id"] not in ids, f"{label}: duplicate id {entry['id']}"
        ids.add(entry["id"])
        key = (entry["lang"], entry["prompt"])
        assert key not in prompts, f"{label}: duplicate prompt {key}"
        prompts.add(key)
        assert entry["answer"].strip(), f"{label}: empty answer {entry['id']}"
        if entry["family"] != "FLAG":
            assert entry["answer"].isdigit() or norm(entry["answer"]) not in norm(entry["prompt"])
        else:
            # Two flags with the same answer name in one language would be ambiguous.
            answer = (entry["lang"], norm(entry["answer"]))
            assert answer not in answers, f"ambiguous flag answer {answer}"
            answers.add(answer)


def write_pack(out_dir, name, items, sources):
    for entry in items:
        entry.pop("links")
        entry["source"] = "wikidata"
    path = f"{out_dir}/{name}.json"
    with open(path, "w", encoding="utf-8", newline="\n") as handle:
        json.dump({"version": 1, "sources": sources, "items": items}, handle,
                  ensure_ascii=False, indent=1, sort_keys=True)
        handle.write("\n")
    print(path, len(items))


def main(out_dir):
    rejected = []
    countries = fetch_countries()
    single = sorted({c["caps"][0] for c in countries.values() if len(c["caps"]) == 1})
    caps = fetch_labels(single)
    elements = fetch_elements(rejected)
    trivia, guessr = [], []
    for lang in LANGS:
        trivia += capital_items(lang, countries, caps, rejected)
        trivia += element_items(lang, elements, rejected)
        guessr += flag_items(lang, countries)
    validate(trivia, "trivia")
    validate(guessr, "guessr")
    sources = [{
        "id": "wikidata", "name": "Wikidata", "url": "https://www.wikidata.org/",
        "license": "CC0-1.0", "retrieved": datetime.date.today().isoformat(),
        "note": "Facts and labels via the public SPARQL endpoint; entity ids are kept per item.",
    }]
    write_pack(out_dir, "trivia_v1", trivia, sources)
    write_pack(out_dir, "guessr_v1", guessr, sources)
    print("rejected", len(rejected), rejected[:6])


if __name__ == "__main__":
    main(sys.argv[1])
