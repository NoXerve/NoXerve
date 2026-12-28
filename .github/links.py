#!/usr/bin/env python3
"""Checks every relative link of the Markdown files that git tracks: the
file it names must exist, and a heading must exist for its anchor, as
GitHub derives anchors from headings. Links inside code are not links."""
import os, re, subprocess, sys

def slug(heading):
    h = re.sub(r'\[([^\]]*)\]\([^)]*\)', r'\1', heading.strip())
    h = h.replace('`', '').lower()
    h = re.sub(r'[^\w\- ]', '', h)
    return h.replace(' ', '-')

def strip_fences(text):
    return re.sub(r'^(```|~~~).*?^\1', '', text, flags=re.S | re.M)

def strip_code(text):
    return re.sub(r'`[^`\n]*`', '', strip_fences(text))

files = subprocess.run(['git', 'ls-files', '*.md'], capture_output=True,
                       text=True, check=True).stdout.split()
anchors = {}
for f in files:
    seen = set()
    for m in re.finditer(r'^#{1,6} (.*)$', strip_fences(open(f).read()), re.M):
        s = n = slug(m.group(1))
        i = 1
        while n in seen:
            n = f'{s}-{i}'
            i += 1
        seen.add(n)
    anchors[os.path.normpath(f)] = seen

bad = 0
for f in files:
    text = strip_code(open(f).read())
    for m in re.finditer(r'\]\(([^)\s]*)\)', text):
        target = m.group(1)
        if re.match(r'[a-z]+:', target) or target.startswith('<'):
            continue
        path, _, anchor = target.partition('#')
        dest = os.path.normpath(os.path.join(os.path.dirname(f), path)) if path else os.path.normpath(f)
        if '[' in target or (path and not os.path.exists(dest)):
            print(f'{f}: no such file: {target}')
            bad += 1
        elif anchor and dest.endswith('.md') and anchor not in anchors.get(dest, set()):
            print(f'{f}: no such heading: {target}')
            bad += 1
sys.exit(1 if bad else 0)
