#!/usr/bin/env python3
"""Build and verify standalone Q2APP2 squashfs app-only OTA artifacts.

Produces three files in --out:
  - q2-app.squashfs   (zstd-19 128 KiB SquashFS containing only /q2nd, <= 8 MiB)
  - q2-app.manifest   (Q2APP2 <version> <app_sha> <image_sha> <platform_lib_sha> <portal_proto>)
  - app-update.json   (structured release metadata checked by q2nd OTA client)
"""
import argparse
import hashlib
import json
from pathlib import Path
import re
import shutil
import subprocess
import tarfile
import tempfile
import tomllib

MAX_IMAGE_BYTES = 8 * 1024 * 1024
APP_OTA_FILES = ('q2-app.squashfs', 'q2-app.manifest', 'app-update.json')
VERSION_RE = re.compile(r'^[0-9]+\.[0-9]+\.[0-9]+$')
HEX64_RE = re.compile(r'^[0-9a-f]{64}$')
HEX40_RE = re.compile(r'^[0-9a-f]{40}$')


def sha256_file(path: Path) -> str:
    with path.open('rb') as stream:
        return hashlib.file_digest(stream, 'sha256').hexdigest()


def cargo_app_version(repo_root: Path) -> str:
    data = tomllib.loads((repo_root / 'crates/q2nd/Cargo.toml').read_text())
    version = data['package']['version']
    if not VERSION_RE.fullmatch(version):
        raise ValueError(f'invalid q2nd Cargo version: {version!r}')
    return version


def platform_sha_from_target_tar(target_tar: Path) -> str:
    with tarfile.open(target_tar, 'r:*') as archive:
        for member in archive.getmembers():
            normalized = member.name.lstrip('./')
            if normalized == 'usr/lib/libq2platform.so':
                if not member.isfile():
                    raise ValueError('usr/lib/libq2platform.so in target archive is not a regular file')
                return hashlib.sha256(archive.extractfile(member).read()).hexdigest()
    raise ValueError(f'usr/lib/libq2platform.so not found in {target_tar}')


def resolve_platform_abi(args) -> tuple[str, int]:
    if args.os_release_json:
        meta = json.loads(args.os_release_json.read_text())
        platform_sha = meta.get('platform_library_sha256', '')
        portal_proto = meta.get('portal_helper', {}).get('protocol', 1)
    elif args.target_tar:
        platform_sha = platform_sha_from_target_tar(args.target_tar)
        portal_proto = args.portal_protocol
    elif args.platform_library_sha256:
        platform_sha = args.platform_library_sha256
        portal_proto = args.portal_protocol
    else:
        raise ValueError('supply one of --os-release-json, --target-tar, or --platform-library-sha256')
    if not HEX64_RE.fullmatch(platform_sha):
        raise ValueError(f'invalid platform_library_sha256: {platform_sha!r}')
    if not isinstance(portal_proto, int) or portal_proto < 1:
        raise ValueError(f'invalid portal_protocol: {portal_proto!r}')
    return platform_sha, portal_proto


def build(player: Path, build_result: Path, out: Path, *, app_version: str,
          platform_sha: str, portal_proto: int, component_lock: Path,
          qemu_user: Path | None = None, sdk: Path | None = None,
          mksquashfs: str = 'mksquashfs') -> dict:
    if not VERSION_RE.fullmatch(app_version):
        raise ValueError(f'invalid app_version: {app_version!r}')
    receipt = json.loads(build_result.read_text())
    if receipt.get('profile') != 'release' or receipt.get('release_eligible') is not True:
        raise ValueError('app OTA requires a release_eligible release build receipt')
    app_sha = sha256_file(player)
    if receipt.get('artifacts', {}).get('q2nd', {}).get('sha256') != app_sha:
        raise ValueError('player binary SHA-256 differs from paired build receipt')
    player_commit = receipt.get('source_commit') or receipt.get('player_commit') or ''
    if not HEX40_RE.fullmatch(player_commit):
        raise ValueError(f'invalid player commit in build receipt: {player_commit!r}')
    components = json.loads(component_lock.read_text())
    os_commit = components.get('q2-os', '')
    linux_commit = components.get('linux', '')
    if not HEX40_RE.fullmatch(os_commit) or not HEX40_RE.fullmatch(linux_commit):
        raise ValueError('component lock missing valid q2-os or linux commit')

    if qemu_user is not None and sdk is not None:
        sysroot = sdk / 'mipsel-buildroot-linux-gnu/sysroot'
        probe = subprocess.run(
            [str(qemu_user), '-L', str(sysroot), str(player), '--version'],
            capture_output=True, text=True, check=True, timeout=30,
        )
        if probe.stdout.strip() != app_version:
            raise ValueError(f'q2nd --version returned {probe.stdout.strip()!r}, expected {app_version!r}')

    out.mkdir(parents=True, exist_ok=True)
    image = out / 'q2-app.squashfs'
    manifest = out / 'q2-app.manifest'
    metadata = out / 'app-update.json'
    for path in (image, manifest, metadata):
        path.unlink(missing_ok=True)

    with tempfile.TemporaryDirectory(prefix='q2-app-ota-') as stage_dir:
        root = Path(stage_dir) / 'root'
        root.mkdir()
        staged = root / 'q2nd'
        shutil.copy2(player, staged)
        staged.chmod(0o755)
        subprocess.run([
            mksquashfs, str(root), str(image),
            '-comp', 'zstd', '-Xcompression-level', '19', '-b', '131072',
            '-all-root', '-no-xattrs', '-mkfs-time', '0', '-all-time', '0',
            '-noappend', '-quiet',
        ], check=True)

    image_bytes = image.stat().st_size
    if not (0 < image_bytes <= MAX_IMAGE_BYTES):
        image.unlink(missing_ok=True)
        raise ValueError(f'q2-app.squashfs size {image_bytes} exceeds {MAX_IMAGE_BYTES} byte limit')
    image_sha = sha256_file(image)
    manifest_line = f'Q2APP2 {app_version} {app_sha} {image_sha} {platform_sha} {portal_proto}\n'
    manifest.write_text(manifest_line, encoding='ascii')
    manifest_sha = sha256_file(manifest)

    record = {
        'schema': 1,
        'format': 'Q2APP2',
        'app_version': app_version,
        'player_commit': player_commit,
        'app_sha256': app_sha,
        'image_sha256': image_sha,
        'image_bytes': image_bytes,
        'manifest_sha256': manifest_sha,
        'platform_library_sha256': platform_sha,
        'portal_protocol': portal_proto,
        'os_commit': os_commit,
        'linux_commit': linux_commit,
    }
    metadata.write_text(json.dumps(record, indent=2) + '\n', encoding='utf-8')
    verify_dir(out, expected_commit=player_commit)
    return record


def verify_dir(directory: Path, *, expected_commit: str | None = None) -> dict:
    image = directory / 'q2-app.squashfs'
    manifest = directory / 'q2-app.manifest'
    metadata = directory / 'app-update.json'
    for path in (image, manifest, metadata):
        if path.is_symlink() or not path.is_file():
            raise ValueError(f'missing app OTA file: {path.name}')
    record = json.loads(metadata.read_text(encoding='utf-8'))
    if record.get('schema') != 1 or record.get('format') != 'Q2APP2':
        raise ValueError('unsupported app-update.json schema or format')
    if expected_commit is not None and record.get('player_commit') != expected_commit:
        raise ValueError('app-update.json player_commit differs from release commit')
    size = image.stat().st_size
    if not (0 < size <= MAX_IMAGE_BYTES) or size != record.get('image_bytes'):
        raise ValueError('q2-app.squashfs size mismatch or exceeds 8 MiB limit')
    if image.read_bytes()[:4] != b'hsqs':
        raise ValueError('q2-app.squashfs is not a valid SquashFS image')
    image_sha = sha256_file(image)
    if image_sha != record.get('image_sha256'):
        raise ValueError('q2-app.squashfs SHA-256 differs from app-update.json')
    manifest_text = manifest.read_text(encoding='ascii')
    expected_line = (
        f"Q2APP2 {record['app_version']} {record['app_sha256']} "
        f"{record['image_sha256']} {record['platform_library_sha256']} {record['portal_protocol']}\n"
    )
    if manifest_text != expected_line:
        raise ValueError('q2-app.manifest does not match app-update.json')
    if sha256_file(manifest) != record.get('manifest_sha256'):
        raise ValueError('q2-app.manifest SHA-256 differs from app-update.json')
    return record


def main():
    repo_root = Path(__file__).resolve().parents[1]
    parser = argparse.ArgumentParser(description=__doc__)
    sub = parser.add_subparsers(dest='action', required=True)
    b = sub.add_parser('build')
    b.add_argument('--player', type=Path, required=True)
    b.add_argument('--build-result', type=Path, required=True)
    b.add_argument('--component-lock', type=Path, required=True)
    b.add_argument('--out', type=Path, required=True)
    b.add_argument('--app-version')
    b.add_argument('--os-release-json', type=Path)
    b.add_argument('--target-tar', type=Path)
    b.add_argument('--platform-library-sha256')
    b.add_argument('--portal-protocol', type=int, default=1)
    b.add_argument('--qemu-user', type=Path)
    b.add_argument('--sdk', type=Path)

    v = sub.add_parser('verify')
    v.add_argument('--directory', type=Path, required=True)
    v.add_argument('--commit')

    args = parser.parse_args()
    if args.action == 'build':
        platform_sha, portal_proto = resolve_platform_abi(args)
        version = args.app_version or cargo_app_version(repo_root)
        record = build(
            args.player, args.build_result, args.out,
            app_version=version, platform_sha=platform_sha, portal_proto=portal_proto,
            component_lock=args.component_lock, qemu_user=args.qemu_user, sdk=args.sdk,
        )
    else:
        record = verify_dir(args.directory, expected_commit=args.commit)
    print(json.dumps(record, indent=2))


if __name__ == '__main__':
    main()
