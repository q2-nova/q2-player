import hashlib
from io import BytesIO
import json
from pathlib import Path
import runpy
import tarfile
import tempfile
import unittest

MOD = runpy.run_path(str(Path(__file__).resolve().parents[2] / 'tools/build-app-ota.py'))


class AppOtaTest(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.root = Path(self.tmp.name)
        self.player = self.root / 'q2nd'
        self.player.write_bytes(b'\x7fELF' + b'0' * 4096)
        self.app_sha = hashlib.sha256(self.player.read_bytes()).hexdigest()
        self.commit = 'a' * 40
        self.platform_sha = 'b' * 64
        self.build_result = self.root / 'result.json'
        self.build_result.write_text(json.dumps({
            'profile': 'release',
            'release_eligible': True,
            'source_commit': self.commit,
            'artifacts': {'q2nd': {'sha256': self.app_sha}},
        }))
        self.component_lock = self.root / 'component-lock.json'
        self.component_lock.write_text(json.dumps({
            'q2-os': 'c' * 40,
            'linux': 'd' * 40,
        }))

    def fake_mksquashfs(self, out_dir: Path, payload: bytes = b'hsqs' + b'\x00' * 512):
        script = self.root / 'fake-mksquashfs'
        # Write a synthetic squashfs header file to the 2nd CLI arg.
        script.write_text(
            f'#!/usr/bin/env python3\n'
            f'import sys\n'
            f'open(sys.argv[2], "wb").write({payload!r})\n'
        )
        script.chmod(0o755)
        return str(script)

    def test_build_and_verify_q2app2_bundle(self):
        out = self.root / 'out'
        record = MOD['build'](
            self.player, self.build_result, out,
            app_version='0.137.0', platform_sha=self.platform_sha, portal_proto=1,
            component_lock=self.component_lock, mksquashfs=self.fake_mksquashfs(out),
        )
        self.assertEqual(record['format'], 'Q2APP2')
        self.assertEqual(record['app_version'], '0.137.0')
        self.assertEqual(record['app_sha256'], self.app_sha)
        manifest = (out / 'q2-app.manifest').read_text()
        self.assertEqual(
            manifest,
            f"Q2APP2 0.137.0 {self.app_sha} {record['image_sha256']} {self.platform_sha} 1\n",
        )
        verified = MOD['verify_dir'](out, expected_commit=self.commit)
        self.assertEqual(verified, record)

    def test_verify_rejects_tampered_manifest_or_image(self):
        out = self.root / 'out'
        MOD['build'](
            self.player, self.build_result, out,
            app_version='0.137.0', platform_sha=self.platform_sha, portal_proto=1,
            component_lock=self.component_lock, mksquashfs=self.fake_mksquashfs(out),
        )
        original = (out / 'q2-app.manifest').read_text()
        (out / 'q2-app.manifest').write_text(original.replace('0.137.0', '0.138.0'))
        with self.assertRaisesRegex(ValueError, 'manifest'):
            MOD['verify_dir'](out, expected_commit=self.commit)
        (out / 'q2-app.manifest').write_text(original)
        (out / 'q2-app.squashfs').write_bytes(b'hsqs' + b'\xff' * 512)
        with self.assertRaisesRegex(ValueError, 'SHA-256'):
            MOD['verify_dir'](out, expected_commit=self.commit)

    def test_platform_sha_from_target_tar(self):
        tar_path = self.root / 'target.tar.gz'
        payload = b'fake-libq2platform'
        with tarfile.open(tar_path, 'w:gz') as archive:
            info = tarfile.TarInfo('./usr/lib/libq2platform.so')
            info.size = len(payload)
            archive.addfile(info, BytesIO(payload))
        sha = MOD['platform_sha_from_target_tar'](tar_path)
        self.assertEqual(sha, hashlib.sha256(payload).hexdigest())


if __name__ == '__main__':
    unittest.main()
