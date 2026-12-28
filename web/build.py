"""Builds the app for the web page: site/app.wasm.gz, its fonts and its other languages.

    python web/build.py [--quick]

The page shows the program itself, not a copy of it. This takes the source in `src`, puts the files of this
folder in place of what only Windows has, compiles it to WebAssembly and packs it. `src` is not changed. Run it
after a change to `src`, look at the page, and commit what is new in `site`.

It stops when a place it wants to change in `src` is not there any more: then the change below has to follow.

What it needs:
- the target wasm32-unknown-unknown of the toolchain named in TOOLCHAIN
- clang with WebAssembly, for SQLite: CLANG, or clang on the path. The one of Emscripten will do, the one of
  Visual Studio has no WebAssembly.
- fontTools for Python
- wasm-opt of Binaryen, if there is one: WASM_OPT, or wasm-opt on the path. The file is a third larger without.

It works in WORK, or in target/web. --quick: built much faster, but larger and slower. For trying out.
"""
import glob
import gzip
import os
import re
import shutil
import subprocess
import sys

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__))).replace('\\', '/')
WORK = os.environ.get('WORK', f'{ROOT}/target/web').replace('\\', '/')
TREE = f'{WORK}/tree'
QUICK = '--quick' in sys.argv
TOOLCHAIN = os.environ.get('TOOLCHAIN', 'stable')
CLANG = os.environ.get('CLANG') or shutil.which('clang') or sys.exit('No clang: set CLANG.')
WASM_OPT = os.environ.get('WASM_OPT') or shutil.which('wasm-opt')
CARGO_HOME = os.environ.get('CARGO_HOME', os.path.expanduser('~/.cargo')).replace('\\', '/')


def read(path):
    with open(path, encoding='utf-8') as f:
        return f.read()


def write(path, text):
    """Leaves a file alone that is already so: cargo builds what is newer."""
    if os.path.exists(path) and read(path) == text:
        return
    os.makedirs(os.path.dirname(path), exist_ok=True)
    with open(path, 'w', encoding='utf-8', newline='\n') as f:
        f.write(text)


def once(text, old, new):
    if text.count(old) != 1:
        sys.exit(f'Not there once, but {text.count(old)} times:\n{old}')
    return text.replace(old, new)


# --- The app ---

changed = {}
WORLD = 'crate::ui::window::web::world::'


def source(file):
    if file not in changed:
        changed[file] = read(f'{ROOT}/src/{file}')
    return changed[file]


def put(file, old, new):
    changed[file] = once(source(file), old, new)


def instead(file, function, code):
    """The function does this. What it did stays there, is never reached, and the compiler leaves it out."""
    text = source(file)
    if text.count(function) != 1:
        sys.exit(f'{file}: not there once: {function}')
    at = text.index('{\n', text.index(function)) + 2
    changed[file] = f'{text[:at]}        {code}\n{text[at:]}'


def change_app():
    # What the browser has instead of the parts of `std` that need an operating system.
    text = re.sub(r'^//![^\n]*\n', '', source('lib.rs'), flags=re.M)
    changed['lib.rs'] = '#![allow(warnings)]\nextern crate webstd as std;\n' + text
    put('ui/window.rs', '#[cfg(test)]\nmod light;', 'pub(crate) mod web;\n#[cfg(test)]\nmod light;')
    changed['ui/gfx.rs'] = read(f'{ROOT}/web/gfx.rs')

    # The history is in memory, and written whenever somebody waits for it.
    put('db.rs', '    fs::create_dir_all(dir).map_err(io_err)?;\n    let path = dir.join(FILE);\n    let checked',
        '    let path = PathBuf::from(":memory:");\n    let checked')
    put('recorder.rs', '''    let thread = std::thread::Builder::new()
        .name("writer".into())
        .spawn(move || run_writer(&mut w, &rx))
        .expect("the writer thread could not be started");
    (tx, thread)''', '''    w.open();
    WRITER.set(Some((w, rx)));
    let _ = std::PUMP.set(pump);
    (tx, std::thread::spawn(|| ()))''')
    changed['recorder.rs'] += '''
thread_local! {
    static WRITER: std::cell::RefCell<Option<(Writer, Receiver<WriterMsg>)>> = const { std::cell::RefCell::new(None) };
}

/// What the writer thread would have done meanwhile.
pub fn pump() {
    let Some((mut w, rx)) = WRITER.take() else { return };
    while let Ok(msg) = rx.try_recv() {
        w.handle(msg);
    }
    WRITER.set(Some((w, rx)));
}
'''

    # What Windows says about this PC comes from the PC that is made up.
    instead('system/startup.rs', 'pub fn list() ->', f'return {WORLD}list_startup();')
    instead('system/startup.rs', 'pub fn set(source', f'return {WORLD}switch(id, on);')
    instead('system/services.rs', 'pub fn list() ->', f'return {WORLD}list_services();')
    instead('system/services.rs', 'pub fn dependents(', 'return Ok(Vec::new());')
    instead('system/services.rs', 'pub fn start(id', f'return {WORLD}turn(id, true);')
    instead('system/services.rs', 'pub fn stop(id', f'return {WORLD}turn(id, false);')
    instead('system/disks.rs', 'pub fn latest(', f'return Ok({WORLD}list_disks());')
    instead('system/disks.rs', 'pub fn space(', f'return Ok({WORLD}list_space(key));')
    instead('system/locks.rs', 'pub fn find(', f'return {WORLD}holders(&path.to_string_lossy());')
    instead('system/locks.rs', 'pub fn pick(', r'return Some(r"D:\Work\report.docx".into());')
    instead('uninstall/mod.rs', 'pub fn begin(', f'return Ok({WORLD}begin(s, app));')
    instead('uninstall/mod.rs', 'pub fn remove(', f'return {WORLD}remove(s, &ticked);')
    put('ui/installed.rs', 'Desk::read().and_then(|d| uninstall::list::registry(&d))', f'{WORLD}list_apps()')
    put('ui/installed.rs', 'Desk::read().and_then(|d| uninstall::list::store(&d))', 'Ok::<_, String>(Vec::new())')
    put('ui/installed.rs', 'Answer::Backups(uninstall::backups())', 'Answer::Backups(Vec::new())')
    instead('ui/installed.rs', 'fn used(mut apps', 'return apps;')
    instead('alerts.rs', 'pub fn list(', f'return Ok({WORLD}list_alerts());')
    instead('alerts.rs', 'pub fn decide(', f'return {WORLD}decide(shared, id, state, done);')
    instead('apps.rs', 'fn icon_bgra(', f'return {WORLD}icon_of(path, px);')
    put('ui/settings.rs', 'Settings::new(shared, setup::installed())', 'Settings::new(shared, true)')
    instead('ui/settings.rs', 'fn logon() ->', f'return Ok({WORLD}LOGON.get());')
    instead('ui/settings.rs', 'fn history_size(', 'return Some(412 << 20);')
    instead('setup/task.rs', 'pub fn register(', f'{WORLD}LOGON.set(at_logon); return Ok(());')
    instead('setup/taskmgr.rs', 'pub fn state() ->',
            f'return if {WORLD}REPLACES.get() {{ Redirect::On }} else {{ Redirect::Off }};')
    instead('setup/taskmgr.rs', 'pub fn set(on_now', f'{WORLD}REPLACES.set(on_now); return Ok(());')
    instead('setup/taskmgr.rs', 'pub fn open_original(', 'return Ok(());')
    instead('sensors/mod.rs', 'pub fn set_cpu_temp(', '*lock(&shared.cpu_temp) = if on { State::Ready { version: '
            '"2.1.0".into(), ours: true } } else { State::Off }; return Ok(());')
    instead('ui/cost.rs', 'pub fn system_sign(', 'return "$".into();')

    # At its end a list lets the page scroll on.
    put('ui/scroll.rs', '            Event::Wheel { delta, .. } => {\n', '''            Event::Wheel { delta, .. } => {
                let to = (self.end() - delta * NOTCH).clamp(0.0, self.most());
                crate::ui::window::web::SCROLLED.set(to != self.end());
''')

    # The other languages are files of their own, which the page loads when somebody begins to use the app.
    text = source('lang.rs')
    a, b = text.index('fn index(lang: Lang)'), text.index('/// Reads blocks of two lines')
    changed['lang.rs'] = text[:a] + '''static LOADED: [OnceLock<Index>; 2] = [OnceLock::new(), OnceLock::new()];

fn index(lang: Lang) -> &'static Index {
    static NONE: Index = Index::new();
    LOADED[usize::from(lang == Lang::Spanish)].get().unwrap_or(&NONE)
}

pub fn load(spanish: bool, file: String) {
    let _ = LOADED[usize::from(spanish)].set(read(file.leak()));
}

''' + text[b:]

    # What does not compile for another processor. None of it is used here.
    for file in ('sensors/driver.rs', 'sensors/pawnio.rs'):
        changed[file] = re.sub(r'include_bytes!\("[^"]*"\)', '&[]', source(file))
    text = source('steady/hang.rs')
    a, b = text.index('#[repr(C, align(16))]\nstruct Aligned'), text.index('/// `win32u.dll+1534`')
    changed['steady/hang.rs'] = text[:a] + 'fn stack(_: HANDLE) -> Vec<usize> {\n    Vec::new()\n}\n\n' + text[b:]
    put('steady/hang.rs', ', RtlLookupFunctionEntry, RtlVirtualUnwind, CONTEXT', '')
    put('steady/hang.rs', '    CONTEXT_FULL_AMD64, UNW_FLAG_NHANDLER,\n', '')
    put('ui/mod.rs', '&raw const ctl as isize', '&raw const ctl as i32')
    # These structures are packed in 32 bits, so their fields cannot be borrowed.
    put('sensors/driver.rs', '&by.DigitalSigner', '&{ by.DigitalSigner }')
    for file in ('single.rs', 'uninstall/run.rs'):
        put(file, 'run.hProcess.is_invalid()', '({ run.hProcess }).is_invalid()')
    for field in ('szTip', 'szInfoTitle', 'szInfo'):
        put('ui/tray.rs', f'&mut data.{field},', f'&mut {{ data.{field} }},')

    for folder, _, files in os.walk(f'{ROOT}/src'):
        for name in files:
            path = f'{folder}/{name}'.replace('\\', '/')
            file = path[len(ROOT) + 5:]
            if file == 'main.rs':
                continue
            if not name.endswith('.rs'):
                os.makedirs(os.path.dirname(f'{TREE}/src/{file}'), exist_ok=True)
                shutil.copy2(path, f'{TREE}/src/{file}')
                continue
            text = changed.get(file) or read(path)
            text = re.sub(r'^ *#\[link\(name = "[^"]*"[^\]]*\)\]\n', '', text, flags=re.M)
            text = re.sub(r'(?:std::time::)?SystemTime::now\(\)', 'std::time::system_now()', text)
            write(f'{TREE}/src/{file}', text)

    write(f'{TREE}/src/ui/window/web.rs', read(f'{ROOT}/web/app.rs'))
    write(f'{TREE}/src/ui/window/web/world.rs', read(f'{ROOT}/web/world.rs'))
    for file in ('std/Cargo.toml', 'std/src/lib.rs', 'Cargo.lock'):
        write(f'{TREE}/{file}', read(f'{ROOT}/web/{file}'))
    version = re.search(r'^version = "(.*?)"', read(f'{ROOT}/Cargo.toml'), re.M)[1]
    write(f'{TREE}/Cargo.toml', once(read(f'{ROOT}/web/Cargo.toml'), 'version = "0.0.0"', f'version = "{version}"'))
    shutil.copytree(f'{ROOT}/assets/icons', f'{TREE}/assets/icons', dirs_exist_ok=True)


# --- Crates that think a browser cannot have what the app has ---

MARK = '.opened-1'  # another number after a change below


def crate(name):
    """Where cargo has it, and where it goes."""
    lock = re.search(rf'name = "{name}"\nversion = "(.*?)"', read(f'{ROOT}/Cargo.lock'))[1]
    found = glob.glob(f'{CARGO_HOME}/registry/src/*/{name}-{lock}')
    return (found or [sys.exit(f'Not in {CARGO_HOME}: {name} {lock}')])[0].replace('\\', '/'), f'{TREE}/{name}'


def change_rusqlite():
    """It would take another crate for SQLite in a browser. It gets the one the app has."""
    at, to = crate('rusqlite')
    if os.path.exists(f'{to}/{MARK}'):
        return
    shutil.copytree(at, to, dirs_exist_ok=True)
    toml = once(read(f'{at}/Cargo.toml'), '[target.\'cfg(not(all(target_family = "wasm", target_os = "unknown")))\''
                '.dependencies.libsqlite3-sys]', '[dependencies.libsqlite3-sys]')
    sys_version = re.search(r'\[dependencies\.libsqlite3-sys\]\nversion = "(.*?)"', toml)[1]
    toml = toml[:toml.index("[target.'cfg(all(target_family")]
    toml += f'[dependencies.libsqlite3-sys]\nversion = "{sys_version}"\n'
    toml = once(toml, '    "ffi-sqlite-wasm-rs",\n', '')
    toml = once(toml, 'ffi-sqlite-wasm-rs = ["dep:sqlite-wasm-rs"]\n', '')
    toml = re.sub(r'(?ms)^\[dev-dependencies\..*?(?=^\[(?!dev-dep))', '', toml)
    toml = re.sub(r'(?ms)^\[\[(test|bench|example)\]\].*?(?=^\[)', '', toml)
    toml = re.sub(r'    "sqlite-wasm-rs\?/[^\n]*\n', '', toml).replace('libsqlite3-sys?/', 'libsqlite3-sys/')
    write(f'{to}/Cargo.toml', toml)
    write(f'{to}/src/lib.rs', re.sub(
        r'#\[cfg\((?:not\()?all\(\s*target_family = "wasm",\s*target_os = "unknown",\s*'
        r'any\(test, feature = "ffi-sqlite-wasm-rs"\)\s*\)\)?\)\]',
        lambda m: '#[cfg(all())]' if 'not(' in m[0] else '#[cfg(any())]', read(f'{at}/src/lib.rs')))
    write(f'{to}/{MARK}', '')


def change_windows(name):
    """They hide outside of Windows, and know their types by processor: 32 bits are nearest."""
    at, to = crate(name)
    if os.path.exists(f'{to}/{MARK}'):
        return
    shutil.copytree(at, to, dirs_exist_ok=True)

    def cfg(m):
        text = m[0]
        # HSTRING has parts that need what only std on Windows has.
        if name != 'windows-strings' or file == 'lib.rs':
            text = re.sub(r'(?<![\w"])windows(?![\w"])', 'all()', text)
        return text.replace('target_arch = "x86"', 'any(target_arch = "x86", target_arch = "wasm32")')

    for folder, _, files in os.walk(at):
        for file in files:
            if not file.endswith('.rs'):
                continue
            text = re.sub(r'#!?\[cfg(?:_attr)?\([^\n]*', cfg, read(f'{folder}/{file}'))
            text = re.sub(r'(#!\[cfg_attr\(\n    )windows,', r'\1all(),', text)
            if name == 'windows-strings' and file == 'hstring.rs':
                text += '''
use std::{ffi::{OsStr, OsString}, path::Path};
impl From<&OsStr> for HSTRING { fn from(s: &OsStr) -> Self { s.to_string_lossy().as_ref().into() } }
impl From<&Path> for HSTRING { fn from(s: &Path) -> Self { s.as_os_str().into() } }
impl From<OsString> for HSTRING { fn from(s: OsString) -> Self { s.as_os_str().into() } }
impl HSTRING { pub fn to_os_string(&self) -> OsString { self.to_string_lossy().into() } }
'''
            write(to + folder.replace('\\', '/')[len(at):] + '/' + file, text)
    write(f'{to}/Cargo.toml', re.sub(r'\[target\.["\']cfg\(windows\)["\']\.dependencies', '[dependencies',
                                     read(f'{at}/Cargo.toml')))
    write(f'{to}/{MARK}', '')


# --- Building ---

def run(*command, **more):
    if subprocess.run(command, **more).returncode:
        sys.exit(1)


def compile_app():
    libc = f'{WORK}/libc'
    shutil.copytree(f'{ROOT}/web/libc', libc, dirs_exist_ok=True)
    sqlite = crate('libsqlite3-sys')[0] + '/sqlite3'
    run(CLANG, '--target=wasm32-unknown-unknown', '-Oz', '-c', f'{libc}/libc.c', '-isystem', libc, '-I', sqlite,
        '-o', f'{WORK}/libc.o')
    # What the app does not use of SQLite stays out.
    without = ['ENABLE_FTS3', 'ENABLE_FTS3_PARENTHESIS', 'ENABLE_FTS5', 'ENABLE_RTREE', 'SOUNDEX',
               'ENABLE_DBSTAT_VTAB', 'ENABLE_STAT4', 'THREADSAFE']
    env = dict(
        os.environ,
        CARGO_TARGET_DIR=f'{WORK}/target',
        CARGO_ENCODED_RUSTFLAGS='\x1f'.join([
            '-Clink-arg=--allow-undefined', f'-Clink-arg={WORK}/libc.o',
            # The file is public: no folders of this PC in it.
            f'--remap-path-prefix={CARGO_HOME}=cargo', f'--remap-path-prefix={TREE}=app']),
        CC_wasm32_unknown_unknown=CLANG,
        AR_wasm32_unknown_unknown=os.path.join(os.path.dirname(CLANG), 'llvm-ar' + os.path.splitext(CLANG)[1]),
        CC_SHELL_ESCAPED_FLAGS='1',
        CFLAGS_wasm32_unknown_unknown=f"-Oz -isystem '{libc}'",
        LIBSQLITE3_FLAGS=' '.join([f'-USQLITE_{name}' for name in without] + [
            '-DSQLITE_THREADSAFE=0', '-DSQLITE_OS_OTHER=1', '-DSQLITE_OMIT_LOAD_EXTENSION',
            '-DLONGDOUBLE_TYPE=double', '-DSQLITE_OMIT_WAL']),
    )
    how = [] if QUICK else ['--release']
    run('cargo', f'+{TOOLCHAIN}', 'build', '--target', 'wasm32-unknown-unknown', *how, cwd=TREE, env=env)
    wasm = f'{WORK}/target/wasm32-unknown-unknown/{"debug" if QUICK else "release"}/taskcontrol.wasm'
    if WASM_OPT and not QUICK:
        run(WASM_OPT, '-Oz', '--all-features', '--strip-debug', '--strip-producers', '-o', f'{WORK}/small.wasm', wasm)
        wasm = f'{WORK}/small.wasm'
    with open(wasm, 'rb') as f:
        # Without a time, so that the same program gives the same file.
        packed = gzip.compress(f.read(), 9, mtime=0)
    with open(f'{ROOT}/site/app.wasm.gz', 'wb') as f:
        f.write(packed)
    print(f'site/app.wasm.gz: {len(packed) // 1024} KB')
    shutil.copy2(f'{TREE}/Cargo.lock', f'{ROOT}/web/Cargo.lock')


def languages():
    for name in ('de', 'es'):
        lines = read(f'{ROOT}/lang/{name}.txt').splitlines(True)
        write(f'{ROOT}/site/lang-{name}.txt', ''.join(line for line in lines if line[:2] in ('en', name)))


def fonts():
    """Roboto with every letter the app can show, and no other."""
    from fontTools import subset
    texts = glob.glob(f'{ROOT}/src/**/*.rs', recursive=True) + glob.glob(f'{ROOT}/lang/*.txt')
    letters = set(range(0x20, 0x7F)) | set(range(0xA0, 0x100))
    for path in texts:
        letters |= {ord(c) for c in read(path) if ord(c) > 0x7E}
    for weight in (400, 500, 700):
        options = subset.Options(flavor='woff', layout_features=['*'], hinting=False)
        font = subset.load_font(f'{ROOT}/assets/fonts/Roboto-{weight}.ttf', options)
        font['head'].modified = 0
        options.recalc_timestamp = font.recalcTimestamp = False
        small = subset.Subsetter(options)
        small.populate(unicodes=letters)
        small.subset(font)
        subset.save_font(font, f'{ROOT}/site/fonts/app-{weight}.woff', options)


change_app()
change_rusqlite()
for part in ['', '-collections', '-core', '-future', '-numerics', '-reference', '-result', '-strings', '-threading',
             '-time']:
    change_windows('windows' + part)
languages()
fonts()
compile_app()
