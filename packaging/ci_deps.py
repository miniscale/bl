"""Optional Windows CI cache for Cargo's per-package build directories (Python 3.11+)."""

import hashlib
import json
import os
from pathlib import Path
import shutil
import stat
import subprocess
import sys
import tomllib


CRATES_IO = 'registry+https://github.com/rust-lang/crates.io-index'
STAGING = Path('target/ci-deps')
MAX_BYTES = 2560 * 1024 * 1024


def dependencies():
    manifest = tomllib.loads(Path('Cargo.toml').read_text(encoding='utf-8'))
    lock = tomllib.loads(Path('Cargo.lock').read_text(encoding='utf-8'))
    root = manifest['package']
    # A release bump changes both files. Ignore only this package's version.
    version = root.pop('version')
    registry, excluded = set(), set()
    for package in lock['package']:
        name = package['name']
        if package.get('source') == CRATES_IO:
            registry.add(name)
        else:
            excluded.add(name)
            if 'source' not in package and name == root['name'] and package['version'] == version:
                del package['version']
    return manifest, lock, registry - excluded - {root['name']}


def cache_key(profile, manifest, lock):
    env = os.environ
    inputs = [manifest, lock, profile, env['DEPS_INPUTS'], env['ImageOS'], env['ImageVersion'],
              env['RUNNER_ARCH'], env['GITHUB_REPOSITORY_ID'], str(Path.cwd()),
              subprocess.check_output(['rustc', '-vV'], text=True, timeout=30),
              subprocess.check_output(['cargo', '-Vv'], text=True, timeout=30),
              env.get('RUSTFLAGS'), env.get('CARGO_ENCODED_RUSTFLAGS')]
    digest = hashlib.sha256(json.dumps(inputs, sort_keys=True).encode()).hexdigest()
    return f'windows-msvc-deps-v1-{profile}-{digest}'


def fingerprint(folder, allowed, key):
    """Reject incomplete, oversized or unexpected trees before activating a restore."""
    digest = hashlib.sha256(key.encode())
    size = 0
    crates = list(folder.iterdir())
    if not crates or any(p.name not in allowed or not p.is_dir() for p in crates):
        raise ValueError('Unexpected package in dependency cache')
    for path in sorted(folder.rglob('*')):
        info = path.lstat()
        if path.is_symlink() or getattr(info, 'st_file_attributes', 0) & stat.FILE_ATTRIBUTE_REPARSE_POINT:
            raise ValueError('Links are not allowed in dependency cache')
        if path.is_dir():
            continue
        size += info.st_size
        if not path.is_file() or size > MAX_BYTES:
            raise ValueError('Invalid file or dependency cache too large')
        digest.update(path.relative_to(folder).as_posix().encode() + b'\0')
        with path.open('rb') as stream:
            digest.update(hashlib.file_digest(stream, 'sha256').digest())
    if not size:
        raise ValueError('Empty dependency cache')
    print(f'{len(crates)} crates.io packages, {size / 1024**2:.0f} MiB before compression')
    return digest.hexdigest()


def stage(build, allowed, key):
    # Same-volume hard links: do not copy gigabytes or modify the build tree.
    data = STAGING / 'build'
    STAGING.mkdir()
    for crate in build.iterdir():
        if crate.name in allowed and crate.is_dir():
            shutil.copytree(crate, data / crate.name, copy_function=os.link, symlinks=True)
    seal = fingerprint(data, allowed, key)
    (STAGING / 'digest').write_text(seal, encoding='ascii')


def activate(build, allowed, key):
    data = STAGING / 'build'
    if (STAGING / 'digest').read_text(encoding='ascii') != fingerprint(data, allowed, key):
        raise ValueError('Dependency cache digest mismatch')
    # Never mix a failed/partial extraction into Cargo's active directory.
    build.parent.mkdir(exist_ok=True)
    if build.exists():
        raise FileExistsError(build)
    data.rename(build)


def main(operation):
    env = os.environ
    if env.get('GITHUB_ACTIONS') != 'true' or env.get('GITHUB_REF') != 'refs/heads/main':
        raise ValueError('Only the trusted main workflow may use this cache')
    profile = {'test': 'debug', 'build': 'release'}[env['GITHUB_JOB']]
    build = Path('target') / profile / 'build'
    manifest, lock, allowed = dependencies()
    if operation == 'key':
        key = cache_key(profile, manifest, lock)
        result = f'key={key}'
    elif operation == 'stage':
        stage(build, allowed, env['DEPS_KEY'])
        result = 'ready=true'
    elif operation == 'activate':
        activate(build, allowed, env['DEPS_KEY'])
        return
    else:
        raise ValueError(operation)
    with open(env['GITHUB_OUTPUT'], 'a', encoding='utf-8') as output:
        print(result, file=output)


if __name__ == '__main__':
    main(sys.argv[1])
