"""收集公开渠道的累计下载统计，按来源保留最后一次有效数据。"""

import base64
from datetime import datetime, timezone
import json
import os
import re
import time
from urllib.error import HTTPError, URLError
from urllib.request import HTTPRedirectHandler, Request, build_opener


GITHUB_API = 'https://api.github.com/repos/nomo-md/nomo'
ATOMGIT_API = 'https://api.atomgit.com/api/v5/repos/nomo-md/nomo'
INDEX_BRANCH = 'atomgit-release-index'
SNAPSHOT_PATH = 'statistics/downloads.json'
PLATFORMS = ('windows', 'macos', 'linux', 'other')


class NoRedirect(HTTPRedirectHandler):
    def redirect_request(self, request, fp, code, msg, headers, newurl):
        return None


class ApiError(RuntimeError):
    def __init__(self, operation, status):
        self.status = status
        super().__init__(f'{operation}: HTTP {status}')


def api_json(url, token, *, operation, method='GET', data=None):
    headers = {'Accept': 'application/json', 'User-Agent': 'nomo-download-statistics'}
    if url.startswith(GITHUB_API + '/'):
        headers['Accept'] = 'application/vnd.github+json'
        headers['X-GitHub-Api-Version'] = '2022-11-28'
    if token:
        headers['Authorization'] = f'Bearer {token}'
    if data is not None:
        headers['Content-Type'] = 'application/json'
        data = json.dumps(data).encode('utf-8')
    request = Request(url, data=data, headers=headers, method=method)
    try:
        # 不向重定向目标转发凭据，也不在异常消息中打印请求或响应内容。
        with build_opener(NoRedirect).open(request, timeout=30) as response:
            return json.load(response)
    except HTTPError as error:
        raise ApiError(operation, error.code) from None
    except (URLError, TimeoutError, ValueError):
        raise RuntimeError(f'{operation}: 请求或响应解析失败') from None


def timestamp():
    return datetime.now(timezone.utc).isoformat(timespec='seconds').replace('+00:00', 'Z')


def count_value(value, label):
    if type(value) is not int or value < 0:
        raise RuntimeError(f'{label} 缺少有效的非负整数统计值')
    return value


def package_platform(name):
    """仅识别 Nomo 安装包和明确标注平台的便携包。"""
    name = name.lower()
    if not re.match(r'^nomo[-_.]', name):
        return None
    if name.endswith(('.exe', '.msi', '.msix', '.msixbundle', '.appx', '.appxbundle')):
        return 'windows'
    if name.endswith(('.dmg', '.pkg', '.app.tar.gz', '.app.zip')):
        return 'macos'
    if name.endswith(('.deb', '.rpm', '.appimage')):
        return 'linux'
    # 历史发布的免安装版为 Nomo_版本_x64.zip；源码归档及普通附件不计入。
    if name.endswith(('.zip', '.tar.gz', '.tar.xz')):
        if re.search(r'[-_.](linux|ubuntu|debian|fedora)[-_.]', name):
            return 'linux'
        if re.search(r'[-_.](macos|darwin|osx)[-_.]', name):
            return 'macos'
        if re.search(r'[-_.](windows|win64|win32)[-_.]', name) or re.search(r'[-_.](x64|x86|x86_64|arm64)(?:-portable)?\.zip$', name):
            return 'windows'
    return None


def paginated_github(path, token):
    page = 1
    while True:
        separator = '&' if '?' in path else '?'
        rows = api_json(f'{GITHUB_API}/{path}{separator}per_page=100&page={page}', token,
                        operation='读取 GitHub 发行统计')
        if not isinstance(rows, list):
            raise RuntimeError('GitHub 分页响应不是列表')
        yield from rows
        if len(rows) < 100:
            return
        page += 1


def github_statistics(token):
    platforms = dict.fromkeys(PLATFORMS, 0)
    release_ids = set()
    asset_ids = set()
    for release in paginated_github('releases', token):
        if release['draft'] or release['id'] in release_ids:
            continue
        release_id = release['id']
        release_ids.add(release_id)
        assets = release['assets']
        # 普通版本的 assets 已包含所有发行附件；超过内嵌列表上限时单独完整分页。
        if len(assets) >= 100:
            assets = paginated_github(f'releases/{release_id}/assets', token)
        for asset in assets:
            platform = package_platform(asset['name'])
            if platform is None or asset['id'] in asset_ids:
                continue
            asset_ids.add(asset['id'])
            platforms[platform] += count_value(asset['download_count'], asset['name'])

    return {'count': sum(platforms.values()), 'observedAt': timestamp(),
            'platforms': platforms, 'releaseCount': len(release_ids), 'assetCount': len(asset_ids)}


def atomgit_statistics(token):
    # 此接口返回整个仓库的累计下载（含 Clone、Pull、源码 ZIP、发行附件），无法单独归属安装包。
    result = api_json(f'{ATOMGIT_API}/download_statistics', token,
                      operation='读取 AtomGit 仓库下载统计')
    count = count_value(result.get('download_statistics_history_total'), 'AtomGit 仓库累计下载')
    latest = max((row.get('pdate', '') for row in result.get('download_statistics_detail', [])
                  if isinstance(row, dict) and isinstance(row.get('pdate'), str)), default='')
    return {'repositoryCount': count, 'observedAt': timestamp(), 'dataThrough': latest or None}


def read_snapshot(token):
    url = f'{GITHUB_API}/contents/{SNAPSHOT_PATH}?ref={INDEX_BRANCH}'
    try:
        response = api_json(url, token, operation='读取上次下载统计快照')
    except ApiError as error:
        if error.status == 404:
            return {}, None
        raise

    if response.get('type') != 'file' or response.get('encoding') != 'base64':
        raise RuntimeError('下载统计快照不是普通 JSON 文件')
    snapshot = json.loads(base64.b64decode(response['content']))
    if not isinstance(snapshot, dict):
        raise RuntimeError('已有下载统计快照格式异常，不覆盖旧文件')
    for key, field in (('github', 'count'), ('atomgit', 'repositoryCount')):
        source = snapshot.get(key)
        if source is not None:
            if not isinstance(source, dict) or not isinstance(source.get('observedAt'), str):
                raise RuntimeError(f'已有 {key} 快照格式异常，不覆盖旧文件')
            count_value(source.get(field), f'已有 {key} 快照')
    return snapshot, response['sha']


def update_snapshot(previous, github_token, atomgit_token):
    snapshot = {'github': previous.get('github'), 'atomgit': previous.get('atomgit'), 'statuses': {}}
    for key, fetch, token in (('github', github_statistics, github_token),
                              ('atomgit', atomgit_statistics, atomgit_token)):
        try:
            snapshot[key] = fetch(token)
            snapshot['statuses'][key] = 'ok'
        except (RuntimeError, KeyError, TypeError, AttributeError, ValueError):
            snapshot['statuses'][key] = 'stale' if snapshot[key] is not None else 'unavailable'
            print(f'::warning::{key} 下载统计暂不可用，状态为 {snapshot["statuses"][key]}')
    snapshot['updatedAt'] = timestamp()
    return snapshot


def publish_snapshot(snapshot, token, sha):
    url = f'{GITHUB_API}/contents/{SNAPSHOT_PATH}'
    for attempt in range(3):
        content = json.dumps(snapshot, ensure_ascii=False, indent=2) + '\n'
        data = {'branch': INDEX_BRANCH, 'message': '更新公开下载统计快照',
                'content': base64.b64encode(content.encode('utf-8')).decode('ascii')}
        if sha is not None:
            data['sha'] = sha
        try:
            api_json(url, token, method='PUT', data=data, operation='写入下载统计快照')
            print(f'已更新 {INDEX_BRANCH}/{SNAPSHOT_PATH}')
            return
        except ApiError as error:
            if error.status not in (409, 422) or attempt == 2:
                raise
            # 避免与发布索引或另一次统计任务的提交冲突，并保留并行任务中的较新有效来源。
            time.sleep(2)
            latest, sha = read_snapshot(token)
            for key in ('github', 'atomgit'):
                old_source = latest.get(key)
                new_source = snapshot.get(key)
                if old_source is not None and (new_source is None or old_source['observedAt'] > new_source['observedAt']):
                    snapshot[key] = old_source
                    snapshot['statuses'][key] = latest.get('statuses', {}).get(key, 'stale')
            snapshot['updatedAt'] = timestamp()


def main():
    github_token = os.environ['GH_TOKEN']
    atomgit_token = os.environ.get('ATOMGIT_TOKEN') or None
    previous, sha = read_snapshot(github_token)
    snapshot = update_snapshot(previous, github_token, atomgit_token)
    publish_snapshot(snapshot, github_token, sha)
    # 部分查询失败保留上次数据并产生工作流警告；所有来源失败时令任务明确失败。
    if 'ok' not in snapshot['statuses'].values():
        raise SystemExit('两个公共来源均未成功刷新')


if __name__ == '__main__':
    main()
