"""Offline tests for the same cache helper used by the two Windows jobs."""

import os
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

import ci_deps as cache


class DependencyCacheTest(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.addCleanup(os.chdir, Path.cwd())
        os.chdir(temp.name)
        self.inputs()
        self.env = patch.dict(os.environ, DEPS_INPUTS='inputs', ImageOS='win', ImageVersion='1',
                              RUNNER_ARCH='X64', GITHUB_REPOSITORY_ID='123', GITHUB_ACTIONS='true',
                              GITHUB_REF='refs/heads/main', GITHUB_JOB='test', GITHUB_OUTPUT='output')
        self.env.start()
        self.addCleanup(self.env.stop)
        self.source = Path('target/debug/build')
        for name in ('serde', 'desktop', 'local-patch', 'extra', 'git-crate'):
            out = self.source / name / 'hash' / 'out'
            out.mkdir(parents=True)
            (out / 'lib.rlib').write_bytes(b'cached')
        self.build = Path('target/fresh/build')
        self.allowed = cache.dependencies()[2]

    def inputs(self, version='1.0.0', dependency='1.2.3', feature='derive'):
        root = f'name = "desktop"\nversion = "{version}"\n'
        Path('Cargo.toml').write_text(f'[package]\n{root}[dependencies]\nserde = {{ features=["{feature}"] }}')
        Path('Cargo.lock').write_text(
            f'[[package]]\n{root}[[package]]\nname="serde"\nversion="{dependency}"\nsource="{cache.CRATES_IO}"\n'
            '[[package]]\nname="local-patch"\nversion="1.0.0"\n'
            '[[package]]\nname="git-crate"\nsource="git+https://example.invalid"\n')

    @patch('ci_deps.subprocess.check_output', return_value='toolchain')
    def test_key_distinguishes_inputs_but_ignores_root_version(self, command):
        def key(profile='debug'):
            return cache.cache_key(profile, *cache.dependencies()[:2])

        first = key()
        self.inputs(version='1.1.0')
        self.assertEqual(key(), first)
        self.assertNotEqual(key('release'), first)
        self.inputs(dependency='1.2.4')
        self.assertNotEqual(key(), first)
        self.inputs(feature='other')
        self.assertNotEqual(key(), first)
        self.inputs()
        for field in ('DEPS_INPUTS', 'ImageVersion', 'RUNNER_ARCH', 'RUSTFLAGS'):
            with patch.dict(os.environ, {field: 'changed'}):
                self.assertNotEqual(key(), first)
        command.return_value = 'new toolchain'
        self.assertNotEqual(key(), first)

    def test_only_locked_registry_packages_survive(self):
        cache.stage(self.source, self.allowed, 'key')
        cache.activate(self.build, self.allowed, 'key')
        self.assertEqual([p.name for p in self.build.iterdir()], ['serde'])
        self.assertTrue((self.source / 'desktop').exists())
        self.assertEqual((self.build / 'serde/hash/out/lib.rlib').read_bytes(), b'cached')

    def test_wrong_key_or_corrupt_archive_never_activates(self):
        cache.stage(self.source, self.allowed, 'key')
        with self.assertRaises(ValueError):
            cache.activate(self.build, self.allowed, 'other')
        (cache.STAGING / 'build/serde/hash/out/lib.rlib').unlink()
        with self.assertRaises(ValueError):
            cache.activate(self.build, self.allowed, 'key')
        self.assertFalse(self.build.exists())

    def test_unknown_package_fails_closed(self):
        cache.stage(self.source, self.allowed, 'key')
        (cache.STAGING / 'build/desktop').mkdir()
        with self.assertRaisesRegex(ValueError, 'Unexpected package'):
            cache.activate(self.build, self.allowed, 'key')
        self.assertFalse(self.build.exists())

    def test_existing_build_is_not_merged(self):
        cache.stage(self.source, self.allowed, 'key')
        with self.assertRaises(FileExistsError):
            cache.activate(self.source, self.allowed, 'key')

    def test_size_limit_and_incompatible_layout_do_not_enable_upload(self):
        with patch.dict(os.environ, DEPS_KEY='key'), patch.object(cache, 'MAX_BYTES', 1):
            with self.assertRaisesRegex(ValueError, 'too large'):
                cache.main('stage')
        self.assertFalse(Path('output').exists())

    def test_other_branch_cannot_stage(self):
        with patch.dict(os.environ, GITHUB_REF='refs/heads/other'):
            with self.assertRaisesRegex(ValueError, 'trusted main'):
                cache.main('stage')
        self.assertFalse(cache.STAGING.exists())


if __name__ == '__main__':
    unittest.main()
