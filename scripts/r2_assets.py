#!/usr/bin/env python3
"""
Sync Tap Color source artwork originals with Cloudflare R2 (S3-compatible API).
Uses only the Python standard library (zero external dependencies).

Subcommands:
  push       [--dry-run] [--jobs=8]  Upload local source images to R2
  pull       [--dry-run] [--jobs=8]  Download source images from R2
  push-dist  [--dry-run] [--jobs=8]  Upload built dist/assets/ to R2 CDN prefix
  status                             Show local vs. R2 sync status
"""

import argparse
import concurrent.futures
import datetime
import hashlib
import hmac
import mimetypes
import os
import sys
import urllib.error
import urllib.parse
import urllib.request
import xml.etree.ElementTree as ET
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parent.parent
ENV_PATH = REPO_ROOT / ".env"
ASSETS_DIR = REPO_ROOT / "public" / "assets"
DIST_ASSETS_DIR = REPO_ROOT / "dist" / "assets"
SOURCE_DIRS = ("paint_by_number", "diamond_art_only")
DIST_DIRS = ("converted", "paint_by_number", "diamond_art_only")
IMAGE_EXTS = {".jpg", ".jpeg", ".png", ".webp"}


def load_env_file(path: Path) -> None:
    """Load simple KEY=VALUE pairs from .env without overriding existing env vars."""
    if not path.is_file():
        return
    for raw_line in path.read_text(encoding="utf-8").splitlines():
        line = raw_line.strip()
        if not line or line.startswith("#") or "=" not in line:
            continue
        key, value = line.split("=", 1)
        key = key.strip()
        if not key:
            continue
        value = value.strip()
        if len(value) >= 2 and value[0] == value[-1] and value[0] in ('"', "'"):
            value = value[1:-1]
        os.environ.setdefault(key, value)


def md5_file(path: Path) -> tuple[str, int]:
    """Return (hex_md5, size_bytes) for a local file."""
    h = hashlib.md5()
    size = 0
    with path.open("rb") as f:
        for chunk in iter(lambda: f.read(65536), b""):
            h.update(chunk)
            size += len(chunk)
    return h.hexdigest(), size


def strip_ns(tag: str) -> str:
    return tag.split("}", 1)[-1] if "}" in tag else tag


class R2Client:
    """Minimal AWS SigV4 S3 client for Cloudflare R2."""

    def __init__(
        self,
        access_key_id: str,
        secret_access_key: str,
        endpoint: str,
        bucket: str,
        region: str = "auto",
    ) -> None:
        self.access_key_id = access_key_id
        self.secret_access_key = secret_access_key
        self.endpoint = endpoint.rstrip("/")
        parsed = urllib.parse.urlparse(self.endpoint)
        if not parsed.scheme or not parsed.netloc:
            raise ValueError(f"Invalid R2 endpoint URL: {self.endpoint!r}")
        self.host = parsed.netloc
        self.bucket = bucket
        self.region = region
        self.service = "s3"

    @staticmethod
    def _sign(key: bytes, msg: str) -> bytes:
        return hmac.new(key, msg.encode("utf-8"), hashlib.sha256).digest()

    def _signing_key(self, date_stamp: str) -> bytes:
        k_date = self._sign(("AWS4" + self.secret_access_key).encode("utf-8"), date_stamp)
        k_region = self._sign(k_date, self.region)
        k_service = self._sign(k_region, self.service)
        return self._sign(k_service, "aws4_request")

    def request(
        self,
        method: str,
        key: str = "",
        query_params: dict[str, str] | None = None,
        body: bytes = b"",
        content_type: str | None = None,
        cache_control: str | None = None,
    ) -> tuple[int, bytes]:
        now = datetime.datetime.now(datetime.timezone.utc)
        amz_date = now.strftime("%Y%m%dT%H%M%SZ")
        date_stamp = now.strftime("%Y%m%d")

        raw_path = f"/{self.bucket}" + (f"/{key.lstrip('/')}" if key else "")
        canonical_uri = urllib.parse.quote(raw_path, safe="/-_.~")

        params = query_params or {}
        canonical_querystring = "&".join(
            f"{urllib.parse.quote(k, safe='-_.~')}={urllib.parse.quote(v, safe='-_.~')}"
            for k, v in sorted(params.items())
        )

        payload_hash = hashlib.sha256(body).hexdigest()
        headers_map: dict[str, str] = {
            "host": self.host,
            "x-amz-content-sha256": payload_hash,
            "x-amz-date": amz_date,
        }
        if cache_control:
            headers_map["cache-control"] = cache_control
        if content_type:
            headers_map["content-type"] = content_type

        sorted_header_names = sorted(headers_map.keys())
        canonical_headers = "".join(f"{k}:{headers_map[k]}\n" for k in sorted_header_names)
        signed_headers = ";".join(sorted_header_names)

        canonical_request = "\n".join([
            method,
            canonical_uri,
            canonical_querystring,
            canonical_headers,
            signed_headers,
            payload_hash,
        ])

        credential_scope = f"{date_stamp}/{self.region}/{self.service}/aws4_request"
        string_to_sign = "\n".join([
            "AWS4-HMAC-SHA256",
            amz_date,
            credential_scope,
            hashlib.sha256(canonical_request.encode("utf-8")).hexdigest(),
        ])

        signature = hmac.new(
            self._signing_key(date_stamp),
            string_to_sign.encode("utf-8"),
            hashlib.sha256,
        ).hexdigest()

        authorization = (
            f"AWS4-HMAC-SHA256 Credential={self.access_key_id}/{credential_scope}, "
            f"SignedHeaders={signed_headers}, Signature={signature}"
        )

        req_headers = {
            "Authorization": authorization,
            "x-amz-content-sha256": payload_hash,
            "x-amz-date": amz_date,
        }
        if cache_control:
            req_headers["Cache-Control"] = cache_control
        if content_type:
            req_headers["Content-Type"] = content_type

        url = f"{self.endpoint}{canonical_uri}"
        if canonical_querystring:
            url = f"{url}?{canonical_querystring}"

        data_arg = body if method in ("PUT", "POST") else None
        req = urllib.request.Request(url, data=data_arg, headers=req_headers, method=method)

        try:
            with urllib.request.urlopen(req, timeout=60) as resp:
                return resp.status, resp.read()
        except urllib.error.HTTPError as exc:
            err_body = exc.read()
            if exc.code == 404:
                return 404, err_body
            detail = err_body.decode("utf-8", errors="replace")[:500]
            raise RuntimeError(
                f"R2 {method} {raw_path} failed with HTTP {exc.code}: {detail}"
            ) from exc

    def ensure_bucket(self) -> None:
        status, _ = self.request("HEAD")
        if status == 404:
            print(f"Bucket '{self.bucket}' not found; creating it...")
            create_status, create_body = self.request("PUT", body=b"")
            if create_status not in (200, 201, 204):
                detail = create_body.decode("utf-8", errors="replace")[:500]
                raise RuntimeError(
                    f"Could not create bucket '{self.bucket}' (HTTP {create_status}): {detail}"
                )

    def list_objects(self, prefix: str) -> dict[str, dict]:
        objects: dict[str, dict] = {}
        continuation_token: str | None = None

        while True:
            params: dict[str, str] = {"list-type": "2", "prefix": prefix}
            if continuation_token:
                params["continuation-token"] = continuation_token
            status, data = self.request("GET", query_params=params)
            if status == 404:
                raise RuntimeError(
                    f"Bucket '{self.bucket}' does not exist on R2. Run 'npm run assets:push' first."
                )

            root = ET.fromstring(data)
            is_truncated = False
            next_token = None
            for elem in root:
                name = strip_ns(elem.tag)
                if name == "Contents":
                    obj_key = ""
                    obj_size = 0
                    obj_etag = ""
                    for child in elem:
                        cname = strip_ns(child.tag)
                        text = (child.text or "").strip()
                        if cname == "Key":
                            obj_key = text
                        elif cname == "Size":
                            obj_size = int(text or "0")
                        elif cname == "ETag":
                            obj_etag = text.strip('"')
                    if obj_key:
                        objects[obj_key] = {"size": obj_size, "etag": obj_etag}
                elif name == "IsTruncated":
                    is_truncated = (elem.text or "").strip().lower() == "true"
                elif name == "NextContinuationToken":
                    next_token = (elem.text or "").strip()

            if not is_truncated or not next_token:
                break
            continuation_token = next_token

        return objects

    def put_object(self, key: str, local_path: Path, cache_control: str | None = None) -> int:
        data = local_path.read_bytes()
        ctype, _ = mimetypes.guess_type(str(local_path))
        self.request(
            "PUT",
            key=key,
            body=data,
            content_type=ctype or "application/octet-stream",
            cache_control=cache_control,
        )
        return len(data)

    def get_object(self, key: str, local_path: Path) -> int:
        status, data = self.request("GET", key=key)
        if status == 404:
            raise FileNotFoundError(f"Object not found in R2 bucket '{self.bucket}': {key}")
        local_path.parent.mkdir(parents=True, exist_ok=True)
        tmp_path = local_path.with_name(local_path.name + ".tmp")
        tmp_path.write_bytes(data)
        os.replace(tmp_path, local_path)
        return len(data)


def build_client_and_prefix() -> tuple[R2Client, str]:
    load_env_file(ENV_PATH)
    access_key = (os.environ.get("ACCESS_KEY_ID") or os.environ.get("R2_ACCESS_KEY_ID") or "").strip()
    secret_key = (os.environ.get("SECRET_ACCESS_KEY") or os.environ.get("R2_SECRET_ACCESS_KEY") or "").strip()
    endpoint = (os.environ.get("ENDPOINT") or os.environ.get("R2_ENDPOINT") or "").strip()
    bucket = (os.environ.get("R2_BUCKET") or "tj-color").strip()
    prefix = (os.environ.get("R2_PREFIX") or "assets").strip().strip("/")

    missing = [
        name
        for name, val in (
            ("ACCESS_KEY_ID", access_key),
            ("SECRET_ACCESS_KEY", secret_key),
            ("ENDPOINT", endpoint),
        )
        if not val
    ]
    if missing:
        raise RuntimeError(
            f"Missing R2 credentials in environment or {ENV_PATH}: {', '.join(missing)}"
        )

    return R2Client(access_key, secret_key, endpoint, bucket), prefix


def collect_local_files(prefix: str) -> dict[str, Path]:
    files: dict[str, Path] = {}
    for folder in SOURCE_DIRS:
        dir_path = ASSETS_DIR / folder
        if not dir_path.is_dir():
            continue
        for entry in sorted(dir_path.iterdir()):
            if entry.is_file() and entry.suffix.lower() in IMAGE_EXTS:
                remote_key = f"{prefix}/{folder}/{entry.name}" if prefix else f"{folder}/{entry.name}"
                files[remote_key] = entry
    return files


def collect_remote_files(client: R2Client, prefix: str) -> dict[str, dict]:
    remote: dict[str, dict] = {}
    for folder in SOURCE_DIRS:
        folder_prefix = f"{prefix}/{folder}/" if prefix else f"{folder}/"
        for key, meta in client.list_objects(folder_prefix).items():
            if Path(key).suffix.lower() in IMAGE_EXTS:
                remote[key] = meta
    return remote


def key_to_local_path(key: str, prefix: str) -> Path:
    rel = key[len(prefix) + 1:] if prefix and key.startswith(prefix + "/") else key
    return ASSETS_DIR / rel


def is_synced(local_path: Path, remote_meta: dict) -> bool:
    local_md5, local_size = md5_file(local_path)
    remote_etag = remote_meta.get("etag", "")
    remote_size = remote_meta.get("size", -1)
    if "-" in remote_etag:
        return local_size == remote_size
    return local_size == remote_size and local_md5 == remote_etag


def format_mb(num_bytes: int) -> str:
    return f"{num_bytes / 1024 / 1024:.2f} MB"


def cmd_push(client: R2Client, prefix: str, dry_run: bool, jobs: int) -> int:
    if not dry_run:
        client.ensure_bucket()
    try:
        remote_files = collect_remote_files(client, prefix)
    except RuntimeError:
        if dry_run:
            remote_files = {}
        else:
            raise
    local_files = collect_local_files(prefix)

    to_upload: list[tuple[str, Path]] = []
    skipped = 0
    for key, path in local_files.items():
        rmeta = remote_files.get(key)
        if rmeta and is_synced(path, rmeta):
            skipped += 1
        else:
            to_upload.append((key, path))

    if dry_run:
        total_bytes = sum(p.stat().st_size for _, p in to_upload)
        print(
            f"[dry-run] Would upload {len(to_upload)} files ({format_mb(total_bytes)}) "
            f"to s3://{client.bucket}/{prefix}/; {skipped} already up to date."
        )
        for key, _ in to_upload[:20]:
            print(f"  upload: {key}")
        if len(to_upload) > 20:
            print(f"  ... and {len(to_upload) - 20} more")
        return 0

    uploaded_bytes = 0
    if to_upload:
        with concurrent.futures.ThreadPoolExecutor(max_workers=max(1, jobs)) as pool:
            futures = {pool.submit(client.put_object, k, p): k for k, p in to_upload}
            for fut in concurrent.futures.as_completed(futures):
                uploaded_bytes += fut.result()

    print(
        f"Pushed to R2 bucket '{client.bucket}': "
        f"{len(to_upload)} uploaded ({format_mb(uploaded_bytes)}), {skipped} skipped (unchanged)."
    )
    return 0


def cmd_pull(client: R2Client, prefix: str, dry_run: bool, jobs: int) -> int:
    remote_files = collect_remote_files(client, prefix)
    to_download: list[tuple[str, Path, int]] = []
    skipped = 0

    for key, rmeta in sorted(remote_files.items()):
        local_path = key_to_local_path(key, prefix)
        if local_path.is_file() and is_synced(local_path, rmeta):
            skipped += 1
        else:
            to_download.append((key, local_path, rmeta["size"]))

    if dry_run:
        total_bytes = sum(sz for _, _, sz in to_download)
        print(
            f"[dry-run] Would download {len(to_download)} files ({format_mb(total_bytes)}) "
            f"from s3://{client.bucket}/{prefix}/; {skipped} already up to date."
        )
        for key, _, _ in to_download[:20]:
            print(f"  download: {key}")
        if len(to_download) > 20:
            print(f"  ... and {len(to_download) - 20} more")
        return 0

    downloaded_bytes = 0
    if to_download:
        with concurrent.futures.ThreadPoolExecutor(max_workers=max(1, jobs)) as pool:
            futures = {pool.submit(client.get_object, k, p): k for k, p, _ in to_download}
            for fut in concurrent.futures.as_completed(futures):
                downloaded_bytes += fut.result()

    print(
        f"Pulled from R2 bucket '{client.bucket}': "
        f"{len(to_download)} downloaded ({format_mb(downloaded_bytes)}), {skipped} skipped (unchanged)."
    )
    return 0


def cmd_status(client: R2Client, prefix: str) -> int:
    local_files = collect_local_files(prefix)
    remote_files = collect_remote_files(client, prefix)

    synced = 0
    modified = 0
    local_only = 0
    remote_only = 0

    for key, path in local_files.items():
        rmeta = remote_files.get(key)
        if not rmeta:
            local_only += 1
        elif is_synced(path, rmeta):
            synced += 1
        else:
            modified += 1

    for key in remote_files:
        if key not in local_files:
            remote_only += 1

    print(
        f"R2 bucket '{client.bucket}' ({prefix}/): "
        f"{synced} synced, {local_only} local-only, {remote_only} remote-only, {modified} modified"
    )
    return 0


def collect_dist_files(cdn_prefix: str) -> dict[str, Path]:
    if not DIST_ASSETS_DIR.is_dir():
        raise RuntimeError(f"Missing {DIST_ASSETS_DIR}. Run 'npm run build' first.")
    files: dict[str, Path] = {}
    for folder in DIST_DIRS:
        dir_path = DIST_ASSETS_DIR / folder
        if not dir_path.is_dir():
            continue
        for entry in sorted(dir_path.iterdir()):
            if entry.is_file():
                remote_key = f"{cdn_prefix}/{folder}/{entry.name}" if cdn_prefix else f"{folder}/{entry.name}"
                files[remote_key] = entry
    return files


def collect_remote_dist_files(client: R2Client, cdn_prefix: str) -> dict[str, dict]:
    remote: dict[str, dict] = {}
    for folder in DIST_DIRS:
        folder_prefix = f"{cdn_prefix}/{folder}/" if cdn_prefix else f"{folder}/"
        remote.update(client.list_objects(folder_prefix))
    return remote


def cmd_push_dist(client: R2Client, cdn_prefix: str, dry_run: bool, jobs: int) -> int:
    local_files = collect_dist_files(cdn_prefix)
    if not dry_run:
        client.ensure_bucket()
    try:
        remote_files = collect_remote_dist_files(client, cdn_prefix)
    except RuntimeError:
        if dry_run:
            remote_files = {}
        else:
            raise

    to_upload: list[tuple[str, Path, str]] = []
    skipped = 0
    for key, path in local_files.items():
        rmeta = remote_files.get(key)
        if rmeta and is_synced(path, rmeta):
            skipped += 1
        else:
            cache_ctrl = (
                "public, max-age=0, must-revalidate"
                if path.name == "manifest.json"
                else "public, max-age=86400, stale-while-revalidate=604800"
            )
            to_upload.append((key, path, cache_ctrl))

    if dry_run:
        total_bytes = sum(p.stat().st_size for _, p, _ in to_upload)
        print(
            f"[dry-run] Would upload {len(to_upload)} dist files ({format_mb(total_bytes)}) "
            f"to s3://{client.bucket}/{cdn_prefix}/; {skipped} already up to date."
        )
        for key, _, _ in to_upload[:20]:
            print(f"  upload: {key}")
        if len(to_upload) > 20:
            print(f"  ... and {len(to_upload) - 20} more")
        return 0

    asset_uploads = [item for item in to_upload if item[1].name != "manifest.json"]
    manifest_uploads = [item for item in to_upload if item[1].name == "manifest.json"]
    uploaded_bytes = 0

    if asset_uploads:
        with concurrent.futures.ThreadPoolExecutor(max_workers=max(1, jobs)) as pool:
            futures = {
                pool.submit(client.put_object, k, p, cc): k
                for k, p, cc in asset_uploads
            }
            for fut in concurrent.futures.as_completed(futures):
                uploaded_bytes += fut.result()

    for k, p, cc in manifest_uploads:
        uploaded_bytes += client.put_object(k, p, cc)

    print(
        f"Pushed dist assets to R2 bucket '{client.bucket}' ({cdn_prefix}/): "
        f"{len(to_upload)} uploaded ({format_mb(uploaded_bytes)}), {skipped} skipped (unchanged)."
    )
    return 0


def main() -> int:
    parser = argparse.ArgumentParser(description="Sync Tap Color source artwork originals with Cloudflare R2.")
    subparsers = parser.add_subparsers(dest="command", required=True)

    for name in ("push", "pull", "push-dist"):
        sub = subparsers.add_parser(name)
        sub.add_argument("--dry-run", action="store_true", help="Show planned transfers without modifying files")
        sub.add_argument("--jobs", "-j", type=int, default=8, help="Number of parallel transfers (default: 8)")

    subparsers.add_parser("status")

    args = parser.parse_args()
    client, prefix = build_client_and_prefix()

    if args.command == "push":
        return cmd_push(client, prefix, dry_run=args.dry_run, jobs=args.jobs)
    if args.command == "pull":
        return cmd_pull(client, prefix, dry_run=args.dry_run, jobs=args.jobs)
    if args.command == "push-dist":
        cdn_prefix = (os.environ.get("R2_CDN_PREFIX") or "cdn/assets").strip().strip("/")
        return cmd_push_dist(client, cdn_prefix, dry_run=args.dry_run, jobs=args.jobs)
    if args.command == "status":
        return cmd_status(client, prefix)
    return 1


if __name__ == "__main__":
    try:
        sys.exit(main())
    except Exception as exc:
        print(f"Error: {exc}", file=sys.stderr)
        sys.exit(1)
