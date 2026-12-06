#!/usr/bin/env python3
"""q6-diff.py <reference module> <adapter module>: a readable diff of two uniwind native style modules
(one line for each style entry or variable). Exit 0 when equal, 1 when not."""
import difflib, re, sys

def entries(text):
    return re.split(r'(?<=\}\]),|(?<=\]),(?=")|(?<=,)(?=")', text)

a, b = (open(p).read() for p in sys.argv[1:3])
lines = list(difflib.unified_diff(entries(a), entries(b), 'reference', 'adapter', n=0, lineterm=''))
print('\n'.join(line[:300] for line in lines) if lines else 'equal')
sys.exit(1 if lines else 0)
