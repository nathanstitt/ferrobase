#!/usr/bin/env python3
"""android-network-config.py set <AndroidManifest.xml> | check <manifest tree>
                             | check-debug <manifest tree> <config tree> | check-release <manifest tree> <config tree>

The network security config of the fixture's Android binary (e2e-native/build-binaries.sh): FOR THE FIXTURE ONLY.
fixture/e2e-network/network_security_config.xml permits cleartext to 10.0.2.2 and localhost, for the local test
server of the flow `queue` of e2e-native/run.sh (plain ws:// on the host). A product binary does not get it.
The debug build type has its own file (fixture/e2e-network/debug/): clear text to each host and the user CAs, for a
dev server on the LAN (`ferrobase dev --lan`). A release binary must never have that file.

  set     sets android:networkSecurityConfig="@xml/network_security_config" on the one <application> element of the
          file (it replaces a value that is there, or adds the attribute). Exit 1 when the file has no <application>
          element or more than one.
  check   reads the output of `aapt2 dump xmltree --file AndroidManifest.xml <apk>` and exits 0 when the application
          element has a networkSecurityConfig attribute; else 1.
  check-debug    `check`, and the config file (`aapt2 dump xmltree --file res/xml/network_security_config.xml <apk>`)
          has a <base-config> that permits clear text and has a trust anchor `user`; else 1.
  check-release  `check`, and the config file has no clear text for a <base-config> and no trust anchor `user`
          (it is not the debug config); else 1.

The <config tree> arguments are the text of aapt2's xmltree. A line `E: name` opens an element, a line `A: key=value`
is an attribute of the last element, and the indent of an element is deeper than the indent of its parent.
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


def parse_config_tree(path):
    """The elements of an aapt2 xmltree text, in document order, each with its name and its attributes."""
    with open(path, encoding='utf-8') as handle:
        lines = handle.read().splitlines()
    elements = []
    stack = []  # (indent, element)
    for line in lines:
        indent = len(line) - len(line.lstrip())
        body = line.strip()
        if body.startswith('E: '):
            while stack and stack[-1][0] >= indent:
                stack.pop()
            element = {'name': body[3:].split(' ')[0], 'attributes': {}}
            elements.append(element)
            stack.append((indent, element))
        elif body.startswith('A: ') and stack:
            match = re.match(r'A: (?:\S+:)?([\w.-]+)(?:\(0x[0-9a-f]+\))?=("[^"]*"|\S+)', body)
            if match:
                stack[-1][1]['attributes'][match.group(1)] = match.group(2).strip('"')
    return elements


def has_clear_text_base(elements):
    return any(e['name'] == 'base-config' and e['attributes'].get('cleartextTrafficPermitted') == 'true' for e in elements)


def has_user_anchor(elements):
    return any(e['name'] == 'certificates' and e['attributes'].get('src') == 'user' for e in elements)


def debug_config_problems(elements):
    """What the config lacks to be the debug config."""
    problems = []
    if not has_clear_text_base(elements):
        problems.append('no <base-config> that permits clear text')
    if not has_user_anchor(elements):
        problems.append('no trust anchor `user`')
    return problems


def release_config_problems(elements):
    """What makes the config a debug config, which a release binary must not have."""
    problems = []
    if has_clear_text_base(elements):
        problems.append('a <base-config> that permits clear text')
    if has_user_anchor(elements):
        problems.append('a trust anchor `user`')
    return problems


def check_with_config(manifest, config, problems_of, message):
    if not check_tree(manifest):
        print(f'error: the application element in {manifest} has no networkSecurityConfig', file=sys.stderr)
        return 1
    problems = problems_of(parse_config_tree(config))
    if problems:
        print(f'error: {message}: ' + '; '.join(problems) + f' ({config})', file=sys.stderr)
        return 1
    return 0


def main(argv):
    if len(argv) == 4 and argv[1] == 'check-debug':
        return check_with_config(argv[2], argv[3], debug_config_problems, 'the config is not the debug network config')
    if len(argv) == 4 and argv[1] == 'check-release':
        return check_with_config(argv[2], argv[3], release_config_problems, 'release manifest has a debug network config')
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
