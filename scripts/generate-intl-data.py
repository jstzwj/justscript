#!/usr/bin/env python3
"""Regenerate the small CLDR tables used by ECMA-402.

Pass a directory containing the unpacked npm packages cldr-core,
cldr-bcp47 cldr-numbers-full, cldr-units-full cldr-localenames-full and cldr-dates-full at 48.1.0
in core, bcp47, numbers, units, localenames and dates.
Also unpack cldr-cal-<name>-full in each CALENDARS folder.
Builds use the checked-in data and do not fetch packages.
"""
import argparse
import json
import pathlib
import re
import shutil


import struct
import zlib

# ECMA-402 sanctioned units and those needed by DurationFormat.
UNITS = set("""acre bit byte celsius centimeter day degree fahrenheit fluid-ounce foot gallon gigabit
gigabyte gram hectare hour inch kilobit kilobyte kilogram kilometer liter megabit megabyte meter
microsecond mile mile-scandinavian milliliter millimeter millisecond minute month nanosecond ounce
percent petabyte pound second stone terabit terabyte week yard year""".split())


def archive(target, rows):
    """A sorted directory of independently compressed UTF-8 records.

    Equal data share one record. Loading data for one locale requires
    decompressing only that record, regardless of how many are supported.
    """
    offset = 0
    index, seen, payload = [], {}, []
    for locale, values in rows:
        for key, value in values.items():
            assert not any(c in key + value for c in "\n\t\r"), (key, value)
        serialized = "".join(f"{k}\t{v}\n" for k, v in sorted(values.items())).encode()
        record = zlib.compress(serialized, 9)
        if record not in seen:
            seen[record] = (offset, len(record))
            payload.append(record)
            offset += len(record)
        start, size = seen[record]
        index.append(f"{locale}\t{start}\t{size}\n")
    header = "".join(index).encode()
    target.write_bytes(struct.pack("<I", len(header)) + header + b"".join(payload))


def resource(directory, package, locale, name):
    path = directory / package / "main" / locale / (name + ".json")
    return read(path)["main"][locale]


CALENDARS = ["buddhist", "chinese", "coptic", "dangi", "ethiopic", "hebrew", "indian",
             "islamic", "japanese", "persian", "roc"]


def flatten(tree, prefix=""):
    for key, value in tree.items():
        if key.startswith("_") or "-alt-" in key and not key.endswith("-alt-leap"):
            continue
        path = prefix + key
        if isinstance(value, dict):
            yield from flatten(value, path + "/")
        elif isinstance(value, str):
            yield path, value


def calendar_patterns(directory, name, calendar):
    folder = "dates" if calendar == "gregorian" else calendar
    calendars = resource(directory, folder, name, "ca-" + calendar)["dates"]["calendars"]
    values = calendars[calendar]
    out = {}
    for key in ["months", "days", "dayPeriods", "eras", "monthPatterns", "dateFormats",
                "timeFormats", "dateTimeFormats", "dateTimeFormats-atTime"]:
        for sub, value in flatten(values.get(key, {})):
            if calendar == "japanese" and key == "eras" and int(sub.split("/")[-1]) < 232:
                continue
            out[f"{key}/{sub}"] = value
    years = values.get("cyclicNameSets", {}).get("years", {}).get("format", {}).get("abbreviated", {})
    for year, label in years.items():
        out["cycle/" + year] = label
    return out


def date_tables(directory):
    for path in sorted((directory / "dates/main").iterdir()):
        name = path.name
        primary = calendar_patterns(directory, name, "gregorian")
        zone = resource(directory, "dates", name, "timeZoneNames")["dates"]["timeZoneNames"]
        out = dict(primary)
        out.update(flatten(zone, "tz/"))
        yield name, out
        for cal in CALENDARS:
            if not (directory / cal / "main" / name / f"ca-{cal}.json").is_file():
                continue
            values = calendar_patterns(directory, name, cal)
            # Only overrides are needed; names and date fields shared across
            # calendar systems come from the base locale's record.
            yield name + "@" + cal, {k:v for k,v in values.items() if primary.get(k) != v}


def zone_names(zones, prefix=""):
    for key, values in zones.items():
        path = prefix + key
        if isinstance(values, list):
            for item in values:
                record = item["usesMetazone"]
                if "_to" not in record:
                    yield "meta/" + path, record["_mzone"]
        else:
            yield from zone_names(values, path + "/")


def display_tables(directory):
    for path in sorted((directory / "localenames/main").iterdir()):
        name = path.name
        def display(part):
            if not (path / (part + ".json")).exists():
                return {}
            return resource(directory, "localenames", name, part)["localeDisplayNames"]
        details = display("localeDisplayNames")
        out = dict(details.get("localeDisplayPattern", {}))
        for part, group in [("territories","region"), ("scripts","script"), ("languages","language"), ("variants","variant")]:
            for code,text in display(part).get(part, {}).items():
                out[f"{group}/{code}"] = text
        for k, v in details.get("types", {}).get("calendar", {}).items():
            out["calendar/" + {"gregorian":"gregory","ethiopic-amete-alem":"ethioaa"}.get(k,k)] = v
        fields = resource(directory, "dates", name, "dateFields")["dates"]["fields"]
        for key, values in fields.items():
            if "displayName" in values:
                out["dateTimeField/" + key] = values["displayName"]
        yield name, out


def number_tables(directory):
    for path in sorted((directory / "numbers/main").iterdir()):
        name = path.name
        numbers = resource(directory, "numbers", name, "numbers")["numbers"]
        out = {"ns": numbers["defaultNumberingSystem"], "minGrouping": numbers["minimumGroupingDigits"]}
        systems = set(["latn", "arab", "arabext", numbers["defaultNumberingSystem"]])
        for system in sorted(systems):
            suffix = "-numberSystem-" + system
            if "symbols" + suffix not in numbers:
                continue
            for k, v in numbers["symbols" + suffix].items():
                out[f"{system}/{k}"] = v
            for k, v in numbers.get("miscPatterns" + suffix, {}).items():
                out[f"{system}/{k}"] = v
            for fmt in ["decimal", "currency", "percent"]:
                source = numbers.get(fmt + "Formats" + suffix, {})
                for k,v in source.items():
                    if isinstance(v, str):
                        out[f"{system}/{fmt}/{k}"] = v
                    if k in ("short","long"):
                        for item in v.values():
                            for magnitude, pattern in item.items():
                                if "-count-" not in magnitude:
                                    continue
                                scale, category = magnitude.split("-count-")
                                out[f"{system}/{fmt}/{k}/{len(scale)-1}/{category}"] = pattern
        currencies = resource(directory, "numbers", name, "currencies")["numbers"]["currencies"]
        for currency, values in currencies.items():
            for k, text in values.items():
                if "displayName" in k or k.startswith("symbol"):
                    out[f"c/{currency}/{k.removeprefix('displayName-count-')}"] = text
        units = resource(directory, "units", name, "units")["units"]
        for width in ("long","short","narrow"):
            for k, values in units[width].items():
                if k=="per":
                    out[f"u/{width}/per"] = values["compoundUnitPattern"]
                _, _, unit = k.partition("-")
                if unit not in UNITS and not ("-per-" in unit and all(u in UNITS for u in unit.split("-per-"))):
                    continue
                for part, text in values.items():
                    if part.startswith("unitPattern-count-") or part in ("displayName", "perUnitPattern"):
                        out[f"u/{width}/{unit}/{part.removeprefix('unitPattern-count-')}"] = text
        for k in ("hm","hms","ms"):
            out["duration/" + k] = units["durationUnit-type-" + k]["durationUnitPattern"]
        fields = resource(directory, "dates", name, "dateFields")["dates"]["fields"]
        for key, values in fields.items():
            if key.split("-")[0] not in ("second","minute","hour","day","week","month","quarter","year"):
                continue
            for k,v in values.items():
                if k.startswith("relative-type-"):
                    out[f"r/{key}/{k[len('relative-type-'):]}"] = v
                if k.startswith("relativeTime-type-"):
                    for cat,pattern in v.items():
                        out[f"r/{key}/{k.split('-')[-1]}/{cat.split('-')[-1]}"] = pattern
        yield name, out


def read(path):
    return json.loads(path.read_text(encoding="utf-8"))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("directory", type=pathlib.Path)
    parser.add_argument("--only", choices=["supplemental","numbers","names","dates"])
    args = parser.parse_args()
    directory = args.directory
    core = directory / "core"
    output = pathlib.Path(__file__).resolve().parents[1] / "crates/js-vm/src/builtins/intl"
    assert read(core / "package.json")["version"] == "48.1.0"
    shutil.copyfile(core / "LICENSE", output / "LICENSE-UNICODE")
    def supplemental(name):
        return read(core / "supplemental" / (name + ".json"))["supplemental"][name]

    entries = {}
    for name, kind in (("plurals","cardinal"),("ordinals","ordinal")):
        rules = read(core / f"supplemental/{name}.json")["supplemental"]["plurals-type-" + kind]
        for locale, record in rules.items():
            formulas = []
            for category, value in record.items():
                formula = value.split("@")[0].strip()
                if formula:
                    formulas.append(category.split("-")[-1] + ":" + formula)
            entries[f"{kind}/{locale}"] = "|".join(formulas)
    ranges = read(core / "supplemental/pluralRanges.json")["supplemental"]["plurals"]
    for locale, record in ranges.items():
        for relation, category in record.items():
            _, _, start, _, end = relation.split("-")
            if category != end:
                entries[f"range/{locale}/{start}/{end}"] = category
    entries.update(zone_names(supplemental("metaZones")["metazoneInfo"]["timezone"]))
    periods = read(core / "supplemental/dayPeriods.json")["supplemental"]["dayPeriodRuleSet"]
    for locale, rules in periods.items():
        result = []
        def minutes(clock):
            hour, minute = map(int, clock.split(":"))
            return hour * 60 + minute
        for key, record in rules.items():
            if "_at" in record:
                start = minutes(record["_at"])
                result.insert(0, f"{start},{start},{key}")
            else:
                result.append(f"{minutes(record['_from'])},{minutes(record['_before'])},{key}")
        entries["periods/" + locale] = " ".join(result)
    if args.only in (None, "dates"):
        archive(output / "dates.dat", date_tables(directory))
    if args.only in (None, "names"):
        archive(output / "names.dat", display_tables(directory))
    if args.only in (None, "numbers"):
        archive(output / "numbers.dat", number_tables(directory))



    # Retain only valid Unicode type sequences, excluding e.g. legacy names
    # with slashes or underscores that cannot occur in locale identifiers.
    aliases = {}
    zones = {}
    for path in sorted((directory / "bcp47/bcp47").glob("*.json")):
        for fields in read(path)["keyword"].values():
            for key, values in fields.items():
                for code, details in values.items():
                    if code.startswith("_"):
                        continue
                    names = details.get("_alias", "").split()
                    preferred = details.get("_preferred", code)
                    for alias in [code] + names:
                        alias = alias.lower()
                        if preferred != alias and re.fullmatch("[a-z0-9]{3,8}(-[a-z0-9]{3,8})*", alias):
                            aliases[f"{key}/{alias}"] = preferred
                    if key == "tz" and names and code != "unk":
                        zone = details.get("_iana", names[0])
                        for name in names[1:]:
                            entries["zoneName/" + name] = names[0]
                        if code not in ("utc", "gmt"):
                            zones[zone] = code[:2].upper()
    meta = read(core / "supplemental/aliases.json")["supplemental"]["metadata"]["alias"]
    for old, record in meta["subdivisionAlias"].items():
        current = record["_replacement"].split()[0]
        if len(current) >= 3:
            aliases["sd/" + old] = current
            aliases["rg/" + old] = current
    entries.update(aliases)
    zones["UTC"] = "001"
    entries["zones"] = " ".join(sorted(zones))
    for region in sorted(set(zones.values())):
        entries["zones/" + region] = " ".join(sorted(z for z in zones if zones[z] == region))

    currencies = supplemental("currencyData")
    # Include historical ISO 4217 codes with display names as well as
    # currencies in active circulation.
    monetary = resource(directory, "numbers", "en", "currencies")["numbers"]["currencies"]
    entries["currencies"] = " ".join(sorted(k for k,v in monetary.items() if "displayName" in v))
    for key, record in currencies["fractions"].items():
        if record["_digits"] != "2":
            entries["digits/" + key] = record["_digits"]
    for region, calendars in supplemental("calendarPreferenceData").items():
        entries["calendars/" + region] = " ".join(
            "gregory" if k == "gregorian" else k for k in calendars if k != "islamic")
    for region, data in supplemental("timeData").items():
        entries["hours/" + region] = {"h":"h12","H":"h23","K":"h11","k":"h24"}[data["_preferred"]]
    for key in ["firstDay", "weekendStart", "weekendEnd"]:
        for region, value in supplemental("weekData")[key].items():
            entries[key + "/" + region] = value
    entries["rtl"] = " ".join(sorted(k for k, v in read(core / "scriptMetadata.json")["scriptMetadata"].items()
        if v.get("rtl") == "YES"))
    entries["locales"] = " ".join(sorted(read(core / "availableLocales.json")["availableLocales"]["full"] + read(core / "defaultContent.json")["defaultContent"]))
    digits = {k:v["_digits"] for k,v in supplemental("numberingSystems").items() if "_digits" in v}
    entries["numbers"] = " ".join(sorted(digits))
    entries.update({"numbers/" + key:value for key, value in digits.items()})
    for path in (directory / "numbers/main").glob("*/numbers.json"):
        name = path.parent.name
        default = read(path)["main"][name]["numbers"]["defaultNumberingSystem"]
        if default != "latn":
            entries["numbering/" + name] = default
    assert "numbering/fa" in entries
    with (output / "cldr.txt").open("w", encoding="utf-8") as data:
        for key, value in sorted(entries.items()):
            print(key, value, sep="\t", file=data)


if __name__ == "__main__":
    main()
