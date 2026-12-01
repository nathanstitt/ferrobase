// node babel-all.cjs <fixture node_modules> <dir with N/<file>> : writes N/<file>.babel or N/<file>.babel.err
const path = require('path'), fs = require('fs');
const [nm, root] = process.argv.slice(2);
const babel = require(path.join(nm, '@babel/core'));
let ok = 0, err = 0;
for (const d of fs.readdirSync(root)) {
  const dir = path.join(root, d);
  for (const f of fs.readdirSync(dir).filter((f) => /\.(js|ts|tsx)$/.test(f))) {
    const file = path.join(dir, f);
    const ts = /\.tsx?$/.test(f);
    try {
      const out = babel.transformSync(fs.readFileSync(file, 'utf8'), {
        filename: file, babelrc: false, configFile: false,
        plugins: [ts ? [path.join(nm, '@babel/plugin-syntax-typescript'), { isTSX: f.endsWith('x') }] : [path.join(nm, 'babel-plugin-syntax-hermes-parser'), { parseLangTypes: 'flow' }],
          path.join(nm, '@react-native/babel-plugin-codegen')],
      });
      fs.writeFileSync(file + '.babel', out.code + '\n'); ok++;
    } catch (e) { fs.writeFileSync(file + '.babel.err', String(e.message).slice(0, 2000)); err++; }
  }
}
console.log('babel ok', ok, 'error', err);
