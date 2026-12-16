#!/usr/bin/env python3
"""Pack and smoke-test unpublished stock or emulator Q2 candidates."""
import argparse
import hashlib
import importlib.util
import json
import re
from pathlib import Path
import shutil
import subprocess
import tempfile
import time

ROOT = Path(__file__).resolve().parents[1]
PINS = ROOT / 'component-lock.json'
KEY_PATHS = {'etc/q2-bootstrap/hostkey', 'root/.ssh/authorized_keys'}
PAGE = 2048
STRIDE = 2112
ERASE = 131072
# crates/q2nd/src/diagnostics.rs DIAGNOSTIC_BUILD: only a build with the
# stall-sampler feature (build-target.py --emulator-diagnostics) contains it.
DIAGNOSTIC_MARKER = b'Q2ND-EMULATOR-DIAGNOSTIC-BUILD'


def sha(data):
    return hashlib.sha256(data).hexdigest()


def git(repo, *args):
    return subprocess.check_output(['git', '-C', repo, *args], text=True).strip()


def os_package(repo, pins):
    if git(repo, 'rev-parse', 'HEAD') != pins['q2-os'] or git(repo, 'status', '--porcelain'):
        raise ValueError('expected a clean q2-os checkout at the locked commit')
    path = repo / 'os/hardware/package.py'
    spec = importlib.util.spec_from_file_location('q2_os_package', path)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def filesystem_tool(tool, cwd, *args):
    if shutil.which(tool):
        cmd = [tool, *args]
    else:
        cmd = ['podman', 'run', '--rm', '--network=none', '--security-opt', 'label=disable',
               '-v', f'{cwd}:/files:ro', '-w', '/files', 'q2-os-build', tool, *args]
    return subprocess.check_output(cmd, cwd=cwd)


def refuse_diagnostic_build(player):
    if DIAGNOSTIC_MARKER in player:
        raise ValueError('q2nd is an emulator diagnostic build (stall sampler); it is not for release')


def check_packed_keys(names):
    if KEY_PATHS.intersection(names) or any(
        n.startswith('etc/dropbear/') and n.endswith('_host_key') for n in names
    ):
        raise ValueError('candidate includes an SSH authorization or host key')


def pack(args, pins, fmt):
    image = args.image.resolve()
    m = json.loads((image / 'artifact.json').read_text())
    if (m.get('diagnostic_ssh') != {'profile': 'disabled'} or m.get('qemu_fixture') is not True
            or m.get('hardware_qualified') is not False or m.get('emulator_shell') is not False):
        raise ValueError('expected a keyless emulator candidate with the serial shell disabled')
    if m['kernel_source_commit'] != pins['linux'] or m['tsrsd']['source_commit'] != pins['tsrs']:
        raise ValueError('kernel or daemon differs from the player lock')
    source = m['app_source_commit']
    if git(ROOT, 'rev-parse', 'HEAD') != source or git(ROOT, 'status', '--porcelain'):
        raise ValueError('use a clean player checkout at the paired application build commit')
    for name in ('xImage', 'rootfs.squashfs', 'rescue.cpio', 'shanling-q2.dtb'):
        path = image / name
        if path.is_symlink() or sha(path.read_bytes()) != m['artifacts'][name]['sha256']:
            raise ValueError(f'candidate artifact differs from the build manifest: {name}')
    names = filesystem_tool('unsquashfs', image, '-ls', 'rootfs.squashfs').decode().splitlines()
    check_packed_keys({n.removeprefix('squashfs-root/') for n in names})
    with (image / 'rescue.cpio').open('rb') as archive:
        listing = subprocess.check_output(['cpio', '-it', '--quiet'], stdin=archive).decode().splitlines()
    check_packed_keys({n.removeprefix('./') for n in listing})
    release = json.loads(filesystem_tool('unsquashfs', image, '-cat', 'rootfs.squashfs',
                                         'etc/q2-os-release.json'))
    if (release.get('release_tag') != args.version or release.get('app_source_commit') != source
            or release.get('kernel_source_commit') != pins['linux'] or not release.get('qemu_fixture')):
        raise ValueError('installed release metadata differs from the selected image or package version')
    for name, digest in [('usr/bin/q2nd', m['app_sha256']),
                         ('usr/libexec/q2-network/q2-portal', m['portal_helper']['sha256']),
                         ('usr/libexec/q2-network/tsrsd', m['tsrsd']['sha256'])]:
        executable = filesystem_tool('unsquashfs', image, '-cat', 'rootfs.squashfs', name)
        if sha(executable) != digest:
            raise ValueError(f'packaged executable differs from paired build: {name}')
        if name == 'usr/bin/q2nd' and not args.allow_diagnostic_build:
            refuse_diagnostic_build(executable)
    print(json.dumps(write_package(args, image, m, fmt), indent=2))


def write_package(args, image, manifest, fmt):
    # A failed readback leaves no final archive.
    args.out.mkdir(parents=True, exist_ok=False)
    with tempfile.TemporaryDirectory(dir=args.out) as tmp:
        staged = Path(tmp) / 'update.tar'
        report = fmt.build_package(image / 'xImage', image / 'rootfs.squashfs', staged,
                                   args.version, args.installed_version)
        check_package(staged, report['update_tar_sha256'], args.version, manifest, fmt)
        staged.rename(args.out / 'update.tar')
    return report


def check_package(package, expected_sha, version, manifest, fmt):
    blobs, report = fmt.read_package(package, expected_sha)
    if report['version'] != version:
        raise ValueError('package readback version differs from the selected version')
    for member, name in ((fmt.KERNEL, 'xImage'), (fmt.ROOTFS, 'rootfs.squashfs')):
        if sha(blobs[member]) != manifest['artifacts'][name]['sha256']:
            raise ValueError(f'package readback differs: {name}')


def stock_image(image, manifest, pins, source, version):
    m = manifest
    if (m.get('qemu_fixture') is not False or m.get('emulator_shell') is not False
            or m.get('diagnostic_ssh') != {'profile': 'disabled'}
            or m.get('integration_hook_present') is not True
            or m.get('os_source_commit') != pins['q2-os']
            or m.get('app_source_commit') != source or m.get('kernel_source_commit') != pins['linux']
            or m.get('tailscale_daemon') != 'rs' or m.get('tsrsd', {}).get('source_commit') != pins['tsrs']):
        raise ValueError('stock candidate needs the locked keyless production image with real services')
    for name in ('xImage', 'rootfs.squashfs', 'rescue.cpio', 'shanling-q2.dtb'):
        path = image / name
        identity = m['artifacts'][name]
        if (path.is_symlink() or not path.is_file() or path.stat().st_size != identity['bytes']
                or sha(path.read_bytes()) != identity['sha256']):
            raise ValueError(f'stock image artifact differs from the build manifest: {name}')

    stock_root(image, pins, source, version)
    with (image / 'rescue.cpio').open('rb') as archive:
        listing = subprocess.check_output(['cpio', '-it', '--quiet'], stdin=archive).decode().splitlines()
    check_packed_keys({name.removeprefix('./') for name in listing})
    for name, digest in [('usr/bin/q2nd', m['app_sha256']),
                         ('usr/libexec/q2-network/q2-portal', m['portal_helper']['sha256']),
                         ('usr/libexec/q2-network/tsrsd', m['tsrsd']['sha256'])]:
        executable = filesystem_tool('unsquashfs', image, '-cat', 'rootfs.squashfs', name)
        if sha(executable) != digest:
            raise ValueError(f'stock executable differs from its installed OS manifest: {name}')
        if name == 'usr/bin/q2nd':
            refuse_diagnostic_build(executable)


def stock_root(image, pins, source, version):
    rootfs = 'rootfs.squashfs'
    listing = filesystem_tool('unsquashfs', image, '-ls', rootfs).decode().splitlines()
    names = {name.removeprefix('squashfs-root/') for name in listing}
    check_packed_keys(names)
    if 'sbin/q2-installed-services' not in names or 'sbin/q2-sim-ready' in names:
        raise ValueError('stock filesystem needs the normal installed service without the QEMU probe')
    release = json.loads(filesystem_tool('unsquashfs', image, '-cat', rootfs, 'etc/q2-os-release.json'))
    if (release.get('qemu_fixture') is not False or release.get('private_configuration_imported') is not False
            or release.get('release_tag') != version or release.get('app_source_commit') != source
            or release.get('kernel_source_commit') != pins['linux']):
        raise ValueError('stock filesystem release metadata differs from the selected sources')



def stock_player_source(head, requested):
    if requested is None:
        return head
    if not re.fullmatch(r'[a-f0-9]{40}', requested):
        raise ValueError('stock player source must be a full commit SHA')
    try:
        git(ROOT, 'merge-base', '--is-ancestor', requested, head)
    except subprocess.CalledProcessError as error:
        raise ValueError('stock player source must be an ancestor of the checkout') from error
    return requested


def paired_build(path, source, manifest, pins):
    raw = path.read_bytes()
    record = json.loads(raw)
    artifacts = record.get('artifacts', {})
    components = record.get('components', {})
    if record.get('profile', 'release') != 'release' or record.get('release_eligible', True) is not True:
        raise ValueError('paired target build is an emulator diagnostic build; it is not for release')
    if (record.get('passed') is not True or record.get('target') != 'mipsel-q2-os-linux-gnu'
            or record.get('source_commit') != source
            or components.get('q2-toolchain') != pins['q2-toolchain']
            or artifacts.get('q2nd', {}).get('sha256') != manifest['app_sha256']
            or artifacts.get('q2-portal', {}).get('sha256') != manifest['portal_helper']['sha256']
            or artifacts.get('q2-portal', {}).get('symbols_receipt_sha256')
            != manifest['portal_helper'].get('symbols_receipt_sha256')):
        raise ValueError('installed stock binaries do not match their paired target build')
    return {'receipt_sha256': sha(raw), 'components': components}

def pack_stock(args, pins, fmt):
    image = args.image.resolve()
    head = git(ROOT, 'rev-parse', 'HEAD')
    source = stock_player_source(head, args.player_commit)
    if source != head and args.paired_build_receipt is None:
        raise ValueError('retained player source requires its paired target build receipt')
    if git(ROOT, 'status', '--porcelain'):
        raise ValueError('use a clean player checkout at the paired application build commit')
    manifest_path = image / 'artifact.json'
    manifest = json.loads(manifest_path.read_text())
    stock_image(image, manifest, pins, source, args.version)
    paired = None
    if args.paired_build_receipt is not None:
        paired = paired_build(args.paired_build_receipt, source, manifest, pins)
    report = write_package(args, image, manifest, fmt)
    report.update(profile='stock-qualification-candidate', hardware_qualified=False,
                  player_commit=source, components=pins, image_manifest_sha256=sha(manifest_path.read_bytes()),
                  starting_version=args.installed_version)
    if paired is not None:
        report['paired_application_build'] = paired
    with (args.out / 'result.json').open('x') as f:
        json.dump(report, f, indent=2)
        f.write('\n')
    print(json.dumps(report, indent=2))


def write_pages(nand, offset, capacity, data):
    if len(data) > capacity:
        raise ValueError('emulator partition too small')
    nand.seek(offset // PAGE * STRIDE)
    for pos in range(0, len(data), PAGE):
        nand.write(data[pos:pos + PAGE].ljust(STRIDE, b'\xff'))


def boot_scope(args, pins):
    receipt_path = getattr(args, 'pack_receipt', None)
    if receipt_path is None:
        return None, None
    raw = receipt_path.read_bytes()
    receipt = json.loads(raw)
    if (receipt.get('profile') != 'stock-qualification-candidate'
            or receipt.get('hardware_qualified') is not False or receipt.get('components') != pins):
        raise ValueError('stock boot requires an unpublished pack receipt for the selected component lock')
    return receipt, sha(raw)


def installed_ready(log, stock):
    if stock and b'Q2_SIM_PLAYER_READY' in log:
        raise ValueError('unexpected emulator fixture marker in stock candidate')
    return b'Q2_INSTALLED_ROOT_READY' in log and (stock or b'Q2_SIM_PLAYER_READY' in log)


def boot(args, fmt, pins):
    # Always use bytes just read from the exact update archive.
    receipt, receipt_sha = boot_scope(args, pins)
    stock = receipt is not None
    blobs, report = fmt.read_package(args.package, receipt['update_tar_sha256'] if stock else None)
    if stock and report['version'] != receipt['version']:
        raise ValueError('stock pack receipt and update archive versions differ')
    args.out.mkdir(parents=True, exist_ok=False)
    work = args.out.resolve()
    if stock:
        with tempfile.TemporaryDirectory(dir=work) as tmp:
            packed = Path(tmp)
            (packed / 'rootfs.squashfs').write_bytes(blobs[fmt.ROOTFS])
            stock_root(packed, pins, receipt['player_commit'], report['version'])
    (work / 'xImage').write_bytes(blobs[fmt.KERNEL])
    volume_cfg = ('[user_data]\nmode=ubi\nimage=userdata.ubifs\nvol_id=0\n'
                  'vol_type=dynamic\nvol_name=user_data\nvol_size=16MiB\n'
                  'vol_flags=autoresize\n')
    containerfile = args.os_repo / 'os/install/TelemetryFixture.Containerfile'
    ubi_key = sha(containerfile.read_bytes() + volume_cfg.encode())[:16]
    ubi_cache_dir = ROOT / 'build/qemu-userdata-cache' / ubi_key
    cached_ubi = ubi_cache_dir / 'userdata.ubi'
    if not cached_ubi.is_file():
        ubi_cache_dir.mkdir(parents=True, exist_ok=True)
        with tempfile.TemporaryDirectory(dir=ubi_cache_dir, prefix='.build-') as tmp_ubi_dir:
            tmp_ubi = Path(tmp_ubi_dir)
            (tmp_ubi / 'userdata').mkdir()
            (tmp_ubi / 'volume.cfg').write_text(volume_cfg)
            subprocess.run(['podman', 'build', '-q', '--iidfile', tmp_ubi / 'mtd-image',
                            '-f', containerfile, args.os_repo / 'os/install'], check=True)
            subprocess.run(['podman', 'run', '--rm', '--network=none', '--security-opt', 'label=disable',
                            '-v', f'{tmp_ubi}:/fixture', '-w', '/fixture',
                            (tmp_ubi / 'mtd-image').read_text().strip(),
                            'sh', '-ec',
                            'mkfs.ubifs -U -r userdata -m 2048 -e 126976 -c 198 -o userdata.ubifs && '
                            'ubinize -o userdata.ubi -m 2048 -p 131072 -s 2048 volume.cfg'], check=True)
            (tmp_ubi / 'userdata.ubi').replace(cached_ubi)
    userdata_ubi = cached_ubi.read_bytes()
    nand_path = work / 'nand.img'
    with nand_path.open('xb') as nand:
        block = bytes([255]) * (1024 * STRIDE)
        for _ in range(64):
            nand.write(block)
        write_pages(nand, 0x100000, 6*1024**2, blobs[fmt.KERNEL])
        write_pages(nand, 0x700000, 75*1024**2, blobs[fmt.ROOTFS])
        write_pages(nand, 0x6440000, 0x18c0000, userdata_ubi)
    console = work / 'serial.log'
    binary = args.qemu.resolve()
    if args.native_qemu:
        command = [binary]
    else:
        command = ['podman', 'run', '--rm', '--cidfile', str(work/'qemu.cid'), '--network=none',
                   '--security-opt', 'label=disable', '-v', f'{binary}:/q2/system:ro',
                   '-v', f'{work}:/fixture', '-w', '/fixture', 'q2-qemu-build', '/q2/system']
    data = getattr(args, 'qemu_data', None)
    if data is not None:
        if not args.native_qemu or not data.is_dir():
            raise ValueError('native QEMU data must name an existing directory')
        command += ['-L', data.resolve()]
    cmd = [*command, '-M','q2,nand-ds35q1ga=on', '-m','128M','-smp','2','-display','none','-monitor','none',
           '-nic','none','-serial','stdio','-kernel','xImage','-drive','if=mtd,format=raw,file=nand.img']
    with console.open('xb') as output:
        proc = subprocess.Popen(cmd,cwd=work,stdin=subprocess.DEVNULL,stdout=output,stderr=subprocess.STDOUT)
        try:
            deadline = time.monotonic() + args.timeout
            while True:
                log = console.read_bytes().splitlines()
                if b'Q2_INSTALL_ROOT_FAILED' in log or any(b'Kernel panic' in l for l in log):
                    raise ValueError(f'kernel or installed root failed; see {console}')
                if installed_ready(log, stock):
                    break
                if proc.poll() is not None or time.monotonic() >= deadline:
                    raise ValueError(f'emulator stopped or timed out before required readiness; see {console}')
                time.sleep(1)
        finally:
            proc.terminate()
            try:
                proc.wait(timeout=5)
            except subprocess.TimeoutExpired:
                proc.kill()
                proc.wait()
            cidfile = work / 'qemu.cid'
            if not args.native_qemu and cidfile.is_file():
                subprocess.run(['podman', 'rm', '--force', '--ignore', cidfile.read_text().strip()],
                               check=True, stdout=subprocess.DEVNULL, timeout=25)
    result = {'update_tar_sha256': report['update_tar_sha256'], 'qemu_sha256': sha(binary.read_bytes()),
              'installed_root_ready': True, 'player_ready': None if stock else True,
              'domain': 'direct kernel boot in QEMU'}
    if stock:
        result.update(profile=receipt['profile'], hardware_qualified=False,
                      pack_receipt_sha256=receipt_sha)
    (work/'result.json').write_text(json.dumps(result, indent=2)+'\n')
    print(json.dumps(result, indent=2))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    sub = parser.add_subparsers(dest='operation', required=True)
    for name in ('pack', 'pack-stock'):
        package = sub.add_parser(name)
        package.add_argument('--image', type=Path, required=True)
        package.add_argument('--version', required=True)
        package.add_argument('--installed-version', required=True)
        if name == 'pack':
            package.add_argument('--allow-diagnostic-build', action='store_true',
                                 help='pack an emulator diagnostic q2nd for local emulator use, never for release')
        if name == 'pack-stock':
            package.add_argument('--player-commit', help='exact retained player commit in this checkout history')
            package.add_argument('--paired-build-receipt', type=Path, help='receipt from the retained player and portal build')
    for name in ('boot', 'boot-stock'):
        emulator = sub.add_parser(name)
        emulator.add_argument('--package', type=Path, required=True)
        emulator.add_argument('--qemu', type=Path, required=True)
        emulator.add_argument('--native-qemu', action='store_true',
                              help='use a QEMU binary built for this host instead of its build container')
        emulator.add_argument('--qemu-data', type=Path, help='optional native QEMU firmware/data directory')
        emulator.add_argument('--timeout', type=int, default=420)
        if name == 'boot-stock':
            emulator.add_argument('--pack-receipt', type=Path, required=True)
    for command in sub.choices.values():
        command.add_argument('--out', type=Path, required=True, help='fresh directory')
        command.add_argument('--component-lock', type=Path, default=PINS)
        command.add_argument('--os-repo', type=lambda x: Path(x).resolve(), required=True)
    args = parser.parse_args()
    pins = json.loads(args.component_lock.read_text())
    fmt = os_package(args.os_repo, pins)
    if args.operation == 'pack':
        pack(args, pins, fmt)
    elif args.operation == 'pack-stock':
        pack_stock(args, pins, fmt)
    else:
        boot(args, fmt, pins)


if __name__ == '__main__':
    main()
