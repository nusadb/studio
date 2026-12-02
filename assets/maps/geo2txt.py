"""Turn the boundary GeoJSON into Studio's compact map files.

One region per line: code<TAB>name<TAB>aliases (|-separated)<TAB>rings (;-separated),
each ring "lon,lat lon,lat …" in hundredths of a degree.
"""
import json, sys

PROV = {
 "Aceh": ("11","ID-AC","Nanggroe Aceh Darussalam|NAD"),
 "Sumatera Utara": ("12","ID-SU","North Sumatra|North Sumatera|Sumut"),
 "Sumatera Barat": ("13","ID-SB","West Sumatra|West Sumatera|Sumbar"),
 "Riau": ("14","ID-RI",""),
 "Jambi": ("15","ID-JA",""),
 "Sumatera Selatan": ("16","ID-SS","South Sumatra|South Sumatera|Sumsel"),
 "Bengkulu": ("17","ID-BE",""),
 "Lampung": ("18","ID-LA",""),
 "Kepulauan Bangka Belitung": ("19","ID-BB","Bangka Belitung|Bangka Belitung Islands|Babel"),
 "Kepulauan Riau": ("21","ID-KR","Riau Islands|Kepri"),
 "DKI Jakarta": ("31","ID-JK","Jakarta|Daerah Khusus Ibukota Jakarta|Daerah Khusus Jakarta|Jakarta Raya|Special Capital Region of Jakarta"),
 "Jawa Barat": ("32","ID-JB","West Java|Jabar"),
 "Jawa Tengah": ("33","ID-JT","Central Java|Jateng"),
 "Daerah Istimewa Yogyakarta": ("34","ID-YO","DI Yogyakarta|Yogyakarta|DIY|Jogja|Special Region of Yogyakarta"),
 "Jawa Timur": ("35","ID-JI","East Java|Jatim"),
 "Banten": ("36","ID-BT",""),
 "Bali": ("51","ID-BA",""),
 "Nusa Tenggara Barat": ("52","ID-NB","West Nusa Tenggara|NTB"),
 "Nusa Tenggara Timur": ("53","ID-NT","East Nusa Tenggara|NTT"),
 "Kalimantan Barat": ("61","ID-KB","West Kalimantan|Kalbar"),
 "Kalimantan Tengah": ("62","ID-KT","Central Kalimantan|Kalteng"),
 "Kalimantan Selatan": ("63","ID-KS","South Kalimantan|Kalsel"),
 "Kalimantan Timur": ("64","ID-KI","East Kalimantan|Kaltim"),
 "Kalimantan Utara": ("65","ID-KU","North Kalimantan|Kaltara"),
 "Sulawesi Utara": ("71","ID-SA","North Sulawesi|Sulut"),
 "Sulawesi Tengah": ("72","ID-ST","Central Sulawesi|Sulteng"),
 "Sulawesi Selatan": ("73","ID-SN","South Sulawesi|Sulsel"),
 "Sulawesi Tenggara": ("74","ID-SG","Southeast Sulawesi|South East Sulawesi|Sultra"),
 "Gorontalo": ("75","ID-GO",""),
 "Sulawesi Barat": ("76","ID-SR","West Sulawesi|Sulbar"),
 "Maluku": ("81","ID-MA","Moluccas"),
 "Maluku Utara": ("82","ID-MU","North Maluku|Malut"),
 "Papua": ("91","ID-PA",""),
 "Papua Barat": ("92","ID-PB","West Papua|Pabar"),
 "Papua Selatan": ("93","ID-PS","South Papua"),
 "Papua Tengah": ("94","ID-PT","Central Papua"),
 "Papua Pegunungan": ("95","ID-PE","Highland Papua|Papua Highlands"),
 "Papua Barat Daya": ("96","ID-PD","Southwest Papua|South West Papua"),
}

def polys(g):
    return g["coordinates"] if g["type"] == "MultiPolygon" else [g["coordinates"]]

def ring_text(ring, step):
    out, last = [], None
    for lon, lat in ring:
        p = (round(lon * 100 / step) * step, round(lat * 100 / step) * step)
        if p != last:
            out.append(f"{p[0]},{p[1]}")
            last = p
    return " ".join(out) if len(out) >= 4 else None

def rings(g, step):
    out = []
    for poly in polys(g):
        # Holes are rare at this scale and drawn as islands anyway; keep the outer ring.
        t = ring_text(poly[0], step)
        if t:
            out.append(t)
    return ";".join(out)

def indonesia(src, dst):
    d = json.load(open(src))
    lines = []
    for f in d["features"]:
        name = f["properties"]["PROVINSI"]
        code, iso, extra = PROV[name]
        aliases = "|".join(a for a in [iso, f"Provinsi {name}"] + extra.split("|") if a)
        lines.append(f"{code}\t{name}\t{aliases}\t{rings(f['geometry'], 1)}")
    lines.sort()
    assert len(lines) == 38
    open(dst, "w").write("\n".join(lines) + "\n")

def world(src, dst):
    d = json.load(open(src))
    lines = []
    for f in d["features"]:
        p = f["properties"]
        code = p["ADM0_A3"] if p["ISO_A3"] == "-99" else p["ISO_A3"]
        names = []
        for k in ["NAME_LONG", "ADMIN", "NAME_EN", "NAME_ID", "FORMAL_EN", "ISO_A2_EH", "ISO_A2", "ADM0_A3", "ISO_A3"]:
            v = p.get(k)
            if v and v != "-99" and v != p["NAME"] and v not in names:
                names.append(v)
        lines.append(f"{code}\t{p['NAME']}\t{'|'.join(names)}\t{rings(f['geometry'], 5)}")
    lines.sort()
    open(dst, "w").write("\n".join(lines) + "\n")

indonesia(sys.argv[1], sys.argv[2])
world(sys.argv[3], sys.argv[4])
