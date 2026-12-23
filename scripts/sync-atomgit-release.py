"""将已发布的 GitHub 发行资产按原始字节同步至 AtomGit。"""

import argparse
import base64
import hashlib
import json
import os
from pathlib import Path
import re
import subprocess
import time
from urllib.error import HTTPError, URLError
from urllib.parse import quote, urlencode, urlparse
from urllib.request import Request, build_opener, HTTPRedirectHandler, urlopen


REPOSITORY = 'nomo-md/nomo'
GITHUB_API = f'https://api.github.com/repos/{REPOSITORY}'
ATOMGIT_API = f'https://api.atomgit.com/api/v5/repos/{REPOSITORY}'
INDEX_BRANCH = 'atomgit-release-index'


class NoRedirect(HTTPRedirectHandler):
    def redirect_request(self, request, fp, code, msg, headers, newurl):
        return None


class ApiError(Exception):
    def __init__(self, operation, status):
        self.status = status
        super().__init__(f'{operation}: HTTP {status}')


def api_json(url, token, *, method='GET', data=None, operation):
    headers = {'Accept': 'application/json', 'User-Agent': 'nomo-release-sync'}
    if url.startswith(GITHUB_API):
        headers['Accept'] = 'application/vnd.github+json'
        headers['X-GitHub-Api-Version'] = '2022-11-28'
    if token:
        headers['Authorization'] = f'Bearer {token}'
    if data is not None:
        headers['Content-Type'] = 'application/json'
        data = json.dumps(data, ensure_ascii=False).encode('utf-8')
    request = Request(url, data=data, headers=headers, method=method)
    try:
        # 避免重定向将 API 访问凭据转发到其他域名。
        with build_opener(NoRedirect).open(request, timeout=60) as response:
            return json.load(response)
    except HTTPError as error:
        raise ApiError(operation, error.code) from None
    except (URLError, TimeoutError, ValueError):
        raise RuntimeError(f'{operation}: 请求或响应解析失败') from None


def tag_ref(remote, tag):
    result = subprocess.run(
        ['git', 'ls-remote', '--tags', remote, f'refs/tags/{tag}', f'refs/tags/{tag}^{{}}'],
        capture_output=True, text=True, timeout=45, check=True,
    )
    return dict((ref, sha) for sha, ref in (line.split() for line in result.stdout.splitlines()))


def wait_for_tag(tag, wait_seconds):
    source = tag_ref(f'https://github.com/{REPOSITORY}.git', tag)
    ref = f'refs/tags/{tag}'
    if ref not in source:
        raise RuntimeError(f'GitHub tag 不存在: {tag}')
    deadline = time.monotonic() + wait_seconds
    while True:
        try:
            target = tag_ref(f'https://atomgit.com/{REPOSITORY}.git', tag)
        except (subprocess.SubprocessError, OSError):
            target = {}
        if target == source:
            print(f'已确认 AtomGit tag {tag} 与 GitHub 一致', flush=True)
            return source[ref], source.get(f'{ref}^{{}}', source[ref])
        if target:
            raise RuntimeError(f'AtomGit tag {tag} 与 GitHub 不一致，请检查镜像')
        remaining = deadline - time.monotonic()
        if remaining <= 0:
            raise RuntimeError(f'等待 AtomGit 镜像同步 tag {tag} 超时，可重新运行同步任务')
        print(f'等待 AtomGit 镜像同步 {tag}', flush=True)
        time.sleep(min(60, remaining))


def digest_file(path):
    with path.open('rb') as stream:
        return f'sha256:{hashlib.file_digest(stream, "sha256").hexdigest()}'


def validate_source(directory, tag, release):
    version = tag.removeprefix('v')
    names = {
        f'Nomo_{version}_x64-setup.exe', f'Nomo_{version}_x64.zip',
        f'Nomo_{version}_aarch64.dmg', 'Nomo_aarch64.app.tar.gz',
        f'Nomo_{version}_amd64.deb', f'Nomo-{version}-1.x86_64.rpm', 'checksums.md5',
    }
    if release.get('tag_name') != tag or release.get('draft'):
        raise RuntimeError(f'GitHub Release {tag} 未正式发布')
    assets = release.get('assets', [])
    published = {asset['name']: asset for asset in assets}
    if set(published) != names or len(assets) != len(names):
        raise RuntimeError(f'GitHub Release {tag} 的发行资产不完整')
    if {file.name for file in directory.iterdir() if file.is_file()} != names:
        raise RuntimeError('待上传目录必须包含完整的七个发行文件')
    for name, asset in published.items():
        file = directory / name
        if file.stat().st_size != asset['size'] or not asset.get('digest'):
            raise RuntimeError(f'GitHub 资产大小或摘要信息不匹配: {name}')
        if digest_file(file) != asset['digest'].lower():
            raise RuntimeError(f'本地资产与 GitHub 发布 SHA-256 不一致: {name}')
    return published


def atomgit_release(tag, token):
    try:
        return api_json(f'{ATOMGIT_API}/releases/{quote(tag, safe="")}', token,
                        operation='读取 AtomGit Release')
    except ApiError as error:
        if error.status == 404:
            return None
        raise


def attachments(release):
    files = {}
    for asset in release.get('assets') or []:
        # AtomGit 同时返回平台生成的源码归档以及实际上传的附件。
        if str(asset.get('type', '')).lower() in {'source', 'source_code'}:
            continue
        name = asset['name']
        if name in files:
            raise RuntimeError(f'AtomGit Release 存在重复附件: {name}')
        files[name] = asset
    return files


def validate_attachment(asset, expected):
    name = expected['name']
    size = asset.get('size')
    digest = asset.get('digest') or asset.get('sha256')
    if digest and not re.fullmatch(r'(?i)(?:sha256:)?[0-9a-f]{64}', digest):
        digest = None
    if size is not None and int(size) != expected['size']:
        raise RuntimeError(f'AtomGit 附件大小冲突: {name}')
    if digest:
        if ':' not in digest:
            digest = f'sha256:{digest}'
        if digest.lower() != expected['digest'].lower():
            raise RuntimeError(f'AtomGit 附件摘要冲突: {name}')
    if digest and size is not None:
        return
    # 部分 API 响应没有摘要或大小，此时读取附件本身进行校验。
    url = asset.get('browser_download_url', '')
    if urlparse(url).scheme != 'https':
        raise RuntimeError(f'AtomGit 附件缺少有效下载地址: {name}')
    try:
        with urlopen(Request(url, headers={'User-Agent': 'nomo-release-sync'}), timeout=120) as response:
            hasher = hashlib.sha256()
            actual_size = 0
            while chunk := response.read(1024 * 1024):
                hasher.update(chunk)
                actual_size += len(chunk)
                if actual_size > expected['size']:
                    raise RuntimeError(f'AtomGit 附件大小冲突: {name}')
    except (HTTPError, URLError, TimeoutError):
        raise RuntimeError(f'AtomGit 附件校验下载失败: {name}') from None
    if actual_size != expected['size'] or f'sha256:{hasher.hexdigest()}' != expected['digest'].lower():
        raise RuntimeError(f'AtomGit 附件与 GitHub 发布字节不一致: {name}')


def upload_attachment(tag, token, path):
    query = urlencode({'file_name': path.name})
    upload = api_json(f'{ATOMGIT_API}/releases/{quote(tag, safe="")}/upload_url?{query}', token,
                      operation=f'获取附件上传地址 {path.name}')
    url = upload['url']
    if urlparse(url).scheme != 'https':
        raise RuntimeError(f'AtomGit 返回无效上传地址: {path.name}')
    headers = dict(upload['headers'])
    headers['Content-Length'] = str(path.stat().st_size)
    try:
        with path.open('rb') as stream:
            request = Request(url, data=stream, headers=headers, method='PUT')
            with build_opener(NoRedirect).open(request, timeout=300) as response:
                response.read()
    except HTTPError as error:
        raise ApiError(f'上传附件 {path.name}', error.code) from None
    except (URLError, TimeoutError, ValueError):
        raise RuntimeError(f'上传附件失败: {path.name}') from None
    print(f'已上传 {path.name}', flush=True)


def wait_for_attachments(tag, token, expected, *, timeout=120):
    deadline = time.monotonic() + timeout
    while True:
        release = atomgit_release(tag, token)
        actual = attachments(release or {})
        extra = actual.keys() - expected.keys()
        if extra:
            raise RuntimeError(f'AtomGit Release 有非预期附件: {sorted(extra)}')
        if actual.keys() == expected.keys():
            for name, asset in actual.items():
                validate_attachment(asset, expected[name])
            return release
        if time.monotonic() >= deadline:
            raise RuntimeError(f'等待 AtomGit 处理附件超时，缺少 {sorted(expected.keys() - actual.keys())}')
        time.sleep(5)


def release_receipt(tag, release, expected):
    actual = attachments(release)
    if (release.get('tag_name') != tag or release.get('prerelease') is not False
            or release.get('release_status') not in {'latest', 'lasted'}
            or actual.keys() != expected.keys()):
        raise RuntimeError(f'AtomGit Release {tag} 尚未满足正式分发条件')
    assets = []
    for name in sorted(expected):
        asset = actual[name]
        url = f'https://atomgit.com/{REPOSITORY}/releases/download/{quote(tag, safe="")}/{quote(name, safe="")}'
        if asset.get('browser_download_url') != url:
            raise RuntimeError(f'AtomGit 附件地址与发布路径不一致: {name}')
        # wait_for_attachments 已核对七个附件的大小及 SHA-256，包括缺少摘要时读取文件验证。
        assets.append({'type': 'attach', 'name': name, 'size': expected[name]['size'],
                       'digest': expected[name]['digest'].lower(), 'browser_download_url': url})
    return {'tag_name': tag, 'prerelease': False, 'release_status': 'latest', 'assets': assets}


def publish_receipt(tag, release, expected, github_token):
    receipt = release_receipt(tag, release, expected)
    contents = json.dumps(receipt, ensure_ascii=False, indent=2) + '\n'
    path = f'releases/{tag}.json'
    message = f'记录 AtomGit {tag} 已校验发行附件'
    ref_url = f'{GITHUB_API}/git/ref/heads/{INDEX_BRANCH}'
    try:
        api_json(ref_url, github_token, operation='读取 AtomGit 发行索引分支')
    except ApiError as error:
        if error.status != 404:
            raise
        # 首次仅创建含发行索引的独立根提交，不把应用源码复制到数据分支。
        tree = api_json(f'{GITHUB_API}/git/trees', github_token, method='POST',
                        operation='初始化 AtomGit 发行索引目录',
                        data={'tree': [{'path': path, 'mode': '100644', 'type': 'blob', 'content': contents}]})
        commit = api_json(f'{GITHUB_API}/git/commits', github_token, method='POST',
                          operation='初始化 AtomGit 发行索引提交',
                          data={'message': message, 'tree': tree['sha'], 'parents': []})
        try:
            api_json(f'{GITHUB_API}/git/refs', github_token, method='POST', operation='创建 AtomGit 发行索引分支',
                     data={'ref': f'refs/heads/{INDEX_BRANCH}', 'sha': commit['sha']})
            print(f'已创建 AtomGit 发行索引 {INDEX_BRANCH}/{path}', flush=True)
            return
        except ApiError as creation_error:
            if creation_error.status != 422:
                raise
            # 分支可能已被另一次初始化创建，继续按现有分支更新单个记录。
            api_json(ref_url, github_token, operation='确认 AtomGit 发行索引分支已创建')

    file_url = f'{GITHUB_API}/contents/{path}'
    for attempt in range(3):
        data = {'branch': INDEX_BRANCH, 'message': message,
                'content': base64.b64encode(contents.encode('utf-8')).decode('ascii')}
        try:
            previous = api_json(f'{file_url}?ref={INDEX_BRANCH}', github_token, operation='读取版本发行索引')
        except ApiError as error:
            if error.status != 404:
                raise
        else:
            if previous.get('type') != 'file' or previous.get('encoding') != 'base64':
                raise RuntimeError(f'发行索引路径不是普通 JSON 文件: {path}')
            try:
                previous_receipt = json.loads(base64.b64decode(previous['content']))
            except ValueError:
                previous_receipt = None
            if previous_receipt == receipt:
                print(f'AtomGit 发行索引已一致: {INDEX_BRANCH}/{path}', flush=True)
                return
            data['sha'] = previous['sha']
        try:
            api_json(file_url, github_token, method='PUT', data=data, operation='写入版本发行索引')
            print(f'已写入 AtomGit 发行索引 {INDEX_BRANCH}/{path}', flush=True)
            return
        except ApiError as error:
            if error.status != 409 or attempt == 2:
                raise
            # Contents API 并行提交冲突时重新读取当前文件，以便保留其他版本索引。
            time.sleep(2)


def sync_release(tag, directory, token, github_token, wait_seconds):
    if not re.fullmatch(r'v\d+\.\d+\.\d+(?:-[0-9A-Za-z.-]+)?', tag):
        raise RuntimeError('无效的发行版本 tag')
    source = api_json(f'{GITHUB_API}/releases/tags/{quote(tag, safe="")}', github_token,
                      operation='读取 GitHub Release')
    expected = validate_source(directory, tag, source)
    tag_sha, commit = wait_for_tag(tag, wait_seconds)
    release = atomgit_release(tag, token)
    description = {'name': source.get('name') or f'Nomo {tag}', 'body': source.get('body') or ''}
    if release is None:
        release = api_json(f'{ATOMGIT_API}/releases', token, method='POST', operation='创建 AtomGit Release',
                           data={**description, 'tag_name': tag, 'target_commitish': commit, 'release_status': 'pre'})
    target_commit = release.get('target_commitish') or ''
    if release.get('tag_name') != tag or (
        re.fullmatch(r'[0-9a-f]{40}', target_commit) and target_commit not in {tag_sha, commit}
    ):
        raise RuntimeError(f'AtomGit Release {tag} 对应提交与 GitHub 不一致')
    current = attachments(release)
    extra = current.keys() - expected.keys()
    if extra:
        raise RuntimeError(f'AtomGit Release 有非预期附件: {sorted(extra)}')
    for name, asset in current.items():
        validate_attachment(asset, expected[name])
        print(f'已确认现有附件 {name}', flush=True)
    # 只有缺少的附件才上传，可以安全重试部分完成的同步。
    for name in sorted(expected.keys() - current.keys()):
        upload_attachment(tag, token, directory / name)
    release = wait_for_attachments(tag, token, expected)
    latest = api_json(f'{GITHUB_API}/releases/latest', github_token, operation='确认 GitHub 最新稳定版本')
    is_latest = latest.get('tag_name') == tag and not source.get('prerelease')
    if is_latest:
        if release.get('prerelease') or release.get('release_status') not in {'latest', 'lasted'}:
            api_json(f'{ATOMGIT_API}/releases/{quote(tag, safe="")}', token, method='PATCH',
                     operation='发布 AtomGit 最新稳定版本', data={**description, 'release_status': 'latest'})
            release = wait_for_attachments(tag, token, expected)
        publish_receipt(tag, release, expected, github_token)
    elif source.get('prerelease'):
        api_json(f'{ATOMGIT_API}/releases/{quote(tag, safe="")}', token, method='PATCH',
                 operation='更新 AtomGit 预发布信息', data={**description, 'release_status': 'pre'})
    # 历史稳定发行不抢占平台当前最新版本。
    print(f'AtomGit {tag} 已校验全部 {len(expected)} 个发行文件', flush=True)
    return is_latest


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('directory', type=Path)
    parser.add_argument('--tag', required=True)
    parser.add_argument('--wait-seconds', type=int, default=1800)
    args = parser.parse_args()
    token = os.environ.get('ATOMGIT_TOKEN')
    if not token:
        raise SystemExit('缺少 ATOMGIT_TOKEN')
    github_token = os.environ.get('GH_TOKEN')
    if not github_token:
        raise SystemExit('缺少 GH_TOKEN，无法记录发行索引')
    try:
        latest = sync_release(args.tag, args.directory, token, github_token, args.wait_seconds)
    except (RuntimeError, ApiError, subprocess.SubprocessError, OSError, KeyError, ValueError) as error:
        raise SystemExit(f'AtomGit 同步失败: {error}') from None
    if output := os.environ.get('GITHUB_OUTPUT'):
        with open(output, 'a', encoding='utf-8') as stream:
            stream.write(f'latest_stable={str(latest).lower()}\n')


if __name__ == '__main__':
    main()
