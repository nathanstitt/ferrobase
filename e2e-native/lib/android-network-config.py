#!/usr/bin/env python3
"""android-network-config.py set <AndroidManifest.xml> | check <aapt2 xmltree output>

The network security config of the fixture's Android binary (e2e-native/build-binaries.sh): FOR THE FIXTURE ONLY.
fixture/e2e-network/network_security_config.xml permits cleartext to 10.0.2.2 and localhost, for the local test
server of the flow `queue` of e2e-native/run.sh (plain ws:// on the host). A product binary does not get it.

  set     sets android:networkSecurityConfig="@xml/network_security_config" on the one <application> element of the
          file (it replaces a value that is there, or adds the attribute). Exit 1 when the file has no <application>
          element or more than one.
  check   reads the output of `aapt2 dump xmltree --file AndroidManifest.xml <apk>` and exits 0 when the application
          element has a networkSecurityConfig attribute; else 1.
"""
import re
import sys
import xml.etree.ElementTree as ElementTree

ANDROID = 'http://schemas.android.com/apk/res/android'
VALUE = '@xml/network_security_config'
START_TAG = re.compile(r'<application(?=[\s>/])[^>]*>', re.S)
ATTRIBUTE = re.compile(r'(\sandroid:networkSecurityConfig\s*=\s*)("[^"]*"|\'[^\']*\')')


def set_config(path):
    with open(path, encoding='utf-8') as handle:
        text = handle.read()
    tags = list(START_TAG.finditer(text))
    if len(tags) != 1:
        raise ValueError(f'{path} has {len(tags)} <application> elements, not one')
    tag = tags[0].group(0)
    if ATTRIBUTE.search(tag):
        new_tag = ATTRIBUTE.sub(lambda m: m.group(1) + f'"{VALUE}"', tag, count=1)
    else:
        new_tag = f'<application android:networkSecurityConfig="{VALUE}"' + tag[len('<application'):]
    text = text[:tags[0].start()] + new_tag + text[tags[0].end():]
    # The result must be XML with the value on the element.
    application = ElementTree.fromstring(text).find('application')
    if application is None or application.get(f'{{{ANDROID}}}networkSecurityConfig') != VALUE:
        raise ValueError(f'the edit of {path} did not set networkSecurityConfig')
    with open(path, 'w', encoding='utf-8') as handle:
        handle.write(text)


def check_tree(path):
    """True when the attributes of the application element have networkSecurityConfig. aapt2 writes the `A:` lines
    of an element right after its `E:` line, before the line of any other element."""
    with open(path, encoding='utf-8') as handle:
        items = [line.strip() for line in handle.read().splitlines()]
    inside = False
    for item in items:
        if item.startswith('E: '):
            if inside:
                return False
            inside = item.startswith('E: application ')
        elif inside and re.match(rf'A: {re.escape(ANDROID)}:networkSecurityConfig\(0x[0-9a-f]+\)=@0x[0-9a-f]+$', item):
            return True
    return False


def main(argv):
    if len(argv) != 3 or argv[1] not in ('set', 'check'):
        print(__doc__.strip().splitlines()[0], file=sys.stderr)
        return 2
    if argv[1] == 'set':
        try:
            set_config(argv[2])
        except (OSError, ValueError, ElementTree.ParseError) as error:
            print(f'error: {error}', file=sys.stderr)
            return 1
        return 0
    if check_tree(argv[2]):
        return 0
    print(f'error: the application element in {argv[2]} has no networkSecurityConfig', file=sys.stderr)
    return 1


if __name__ == '__main__':
    sys.exit(main(sys.argv))
