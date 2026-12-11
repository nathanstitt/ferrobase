#!/usr/bin/env python3
"""android-cleartext.py set <AndroidManifest.xml> | check <aapt2 xmltree output>

The cleartext setting of the fixture's Android binary (e2e-native/build-binaries.sh). It is for the local test
servers only: the `ferrobase serve` servers of e2e-native/run.sh are plain HTTP on the host (http://10.0.2.2:<port>), and a
release build of React Native's template refuses cleartext traffic. A product binary does not get it.

  set     sets android:usesCleartextTraffic="true" on the one <application> element of the file: it replaces the
          value that is there (the template has the placeholder ${usesCleartextTraffic}, which the Gradle plugin of
          React Native makes false in a release build), or adds the attribute. Exit 1 when the file has no
          <application> element or more than one.
  check   reads the output of `aapt2 dump xmltree --file AndroidManifest.xml <apk>` and exits 0 when the application
          element has usesCleartextTraffic=true; else 1.
"""
import re
import sys
import xml.etree.ElementTree as ElementTree

ANDROID = 'http://schemas.android.com/apk/res/android'
START_TAG = re.compile(r'<application(?=[\s>/])[^>]*>', re.S)
ATTRIBUTE = re.compile(r'(\sandroid:usesCleartextTraffic\s*=\s*)("[^"]*"|\'[^\']*\')')


def set_cleartext(path):
    with open(path, encoding='utf-8') as handle:
        text = handle.read()
    tags = list(START_TAG.finditer(text))
    if len(tags) != 1:
        raise ValueError(f'{path} has {len(tags)} <application> elements, not one')
    tag = tags[0].group(0)
    if ATTRIBUTE.search(tag):
        new_tag = ATTRIBUTE.sub(lambda m: m.group(1) + '"true"', tag, count=1)
    else:
        new_tag = '<application android:usesCleartextTraffic="true"' + tag[len('<application'):]
    text = text[:tags[0].start()] + new_tag + text[tags[0].end():]
    # The result must be XML with the value on the element.
    application = ElementTree.fromstring(text).find('application')
    if application is None or application.get(f'{{{ANDROID}}}usesCleartextTraffic') != 'true':
        raise ValueError(f'the edit of {path} did not set usesCleartextTraffic')
    with open(path, 'w', encoding='utf-8') as handle:
        handle.write(text)


def check_tree(path):
    """True when the attributes of the application element have usesCleartextTraffic=true. aapt2 writes the `A:`
    lines of an element right after its `E:` line, before the line of any other element."""
    with open(path, encoding='utf-8') as handle:
        items = [line.strip() for line in handle.read().splitlines()]
    inside = False
    for item in items:
        if item.startswith('E: '):
            if inside:
                return False
            inside = item.startswith('E: application ')
        elif inside and re.match(rf'A: {re.escape(ANDROID)}:usesCleartextTraffic\(0x[0-9a-f]+\)=true$', item):
            return True
    return False


def main(argv):
    if len(argv) == 2 and argv[0] == 'set':
        try:
            set_cleartext(argv[1])
        except (OSError, ValueError, ElementTree.ParseError) as error:
            print(f'error: {error}', file=sys.stderr)
            return 1
        return 0
    if len(argv) == 2 and argv[0] == 'check':
        if check_tree(argv[1]):
            return 0
        print(f'error: the application element in {argv[1]} has no usesCleartextTraffic=true', file=sys.stderr)
        return 1
    print(__doc__, file=sys.stderr)
    return 2


if __name__ == '__main__':
    sys.exit(main(sys.argv[1:]))
