"""Feed the media backend from a loopback HTTP stream with resumable Drive reads."""

from http.client import HTTPException
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import logging
import re
from secrets import token_urlsafe
from threading import Event, Thread
from urllib.error import HTTPError
from urllib.parse import urlsplit
from urllib.request import HTTPRedirectHandler, Request, build_opener


RANGE_SIZE = 4 * 1024 * 1024
LOG = logging.getLogger(__name__)


def is_drive_download(url):
    try:
        parsed = urlsplit(url)
        port = parsed.port
    except ValueError:
        return False
    host = parsed.hostname or ""
    return (parsed.scheme == "https" and port in (None, 443) and parsed.username is None
            and (host in {"drive.google.com", "drive.usercontent.google.com"}
                 or host.endswith(".googleusercontent.com")))


class DriveRedirectHandler(HTTPRedirectHandler):
    def redirect_request(self, request, response, code, message, headers, url):
        if not is_drive_download(url):
            return None
        return super().redirect_request(request, response, code, message, headers, url)


class DriveStream:
    def __init__(self, source, suffix, content_type, content_range, content_length, etag):
        match = re.fullmatch(r"bytes 0-0/([0-9]+)", content_range)
        if content_range and not match:
            raise ValueError("Drive returned an invalid audio range.")
        self.seekable = match is not None
        size = match[1] if match else content_length
        self.size = int(size) if size.isascii() and size.isdecimal() else None
        if self.size == 0:
            raise ValueError("Drive returned an invalid audio size.")
        self.source = source
        self.etag = etag if etag.startswith('"') else ""
        self.content_type = content_type or "application/octet-stream"
        self.path = f"/{token_urlsafe(24)}/audio{suffix}"
        self.closed = Event()
        self.server = ThreadingHTTPServer(("127.0.0.1", 0), DriveStreamHandler)
        self.server.stream = self
        self.url = f"http://127.0.0.1:{self.server.server_port}{self.path}"
        self.thread = Thread(target=self.server.serve_forever, kwargs={"poll_interval": 0.05}, daemon=True)
        self.thread.start()

    def close(self):
        self.closed.set()
        self.server.shutdown()
        self.server.server_close()
        self.thread.join()

    def byte_range(self, header):
        if not header or not self.seekable:
            return 0, self.size
        match = re.fullmatch(r"bytes=([0-9]{0,19})-([0-9]{0,19})", header)
        if not match or not any(match.groups()):
            raise ValueError("Invalid byte range")
        first, last = match.groups()
        start = int(first) if first else max(0, self.size - int(last))
        end = min(self.size, int(last) + 1) if first and last else self.size
        if start >= end:
            raise ValueError("Unsatisfiable byte range")
        return start, end

    def copy(self, start, end, output):
        opener = build_opener(DriveRedirectHandler())
        offset = start
        request_end = min(start + RANGE_SIZE, end) if self.seekable else end
        failures = 0
        while not self.closed.is_set() and (end is None or offset < end):
            headers = {"Accept-Encoding": "identity"}
            if self.seekable:
                headers["Range"] = f"bytes={offset}-{request_end - 1}"
                if self.etag:
                    headers["If-Range"] = self.etag
            try:
                request = Request(self.source, headers=headers)
                with opener.open(request, timeout=10) as response:
                    response_end = self.response_end(response, offset, request_end)
                    while not self.closed.is_set() and (response_end is None or offset < response_end):
                        read_size = 65536 if response_end is None else min(65536, response_end - offset)
                        data = response.read1(read_size)
                        if not data:
                            if response_end is None:
                                return
                            break
                        try:
                            output.write(data)
                        except OSError:
                            # The player closed this request, for example to seek.
                            return
                        offset += len(data)
                if offset == response_end:
                    if offset == end:
                        return
                    # A valid 206 can return a shorter range than requested.
                    request_end = min(offset + RANGE_SIZE, end)
                    failures = 0
                    continue
            except HTTPError as error:
                error.close()
                if error.code not in {408, 500, 502, 503, 504}:
                    self.report_failure(offset, f"Google Drive returned HTTP {error.code}.")
                    return
            except (OSError, HTTPException):
                pass
            except ValueError as error:
                self.report_failure(offset, str(error))
                return
            failures += 1
            if failures >= 3 or (offset and not self.seekable):
                self.report_failure(offset, "The connection dropped and playback could not resume.")
                return
            if self.closed.wait(0.2 * failures):
                return

    def report_failure(self, offset, reason):
        if not self.closed.is_set():
            LOG.warning("Google Drive audio stopped at byte %d. %s", offset, reason)

    def response_end(self, response, offset, end):
        mime = response.headers.get_content_type()
        encoding = response.headers.get("Content-Encoding", "identity")
        if mime.startswith("text/") or mime in {"application/xhtml+xml", "application/json"} or encoding != "identity":
            raise ValueError("Drive returned a response that cannot be streamed.")
        if self.etag and response.headers.get("ETag", self.etag) != self.etag:
            raise ValueError("The Drive file changed during playback.")
        if self.seekable and response.status == 206:
            match = re.fullmatch(r"bytes ([0-9]+)-([0-9]+)/([0-9]+)", response.headers.get("Content-Range", ""))
            if match:
                first, last, total = map(int, match.groups())
                if total == self.size and first == offset and offset <= last < end:
                    return last + 1
        if (response.status == 200 and offset == 0 and end == self.size
                and (not self.etag or response.headers.get("ETag") == self.etag)):
            return end
        raise ValueError("Drive returned an unexpected audio range.")


class DriveStreamHandler(BaseHTTPRequestHandler):
    def setup(self):
        self.request.settimeout(10)
        super().setup()

    def do_HEAD(self):
        self.serve_audio(send_body=False)

    def do_GET(self):
        self.serve_audio(send_body=True)

    def serve_audio(self, *, send_body):
        stream = self.server.stream
        if self.path != stream.path or stream.closed.is_set():
            self.send_error(404)
            return
        header = self.headers.get("Range")
        try:
            start, end = stream.byte_range(header)
        except ValueError:
            self.send_response(416)
            self.send_header("Content-Range", f"bytes */{stream.size}")
            self.send_header("Content-Length", "0")
            self.end_headers()
            return
        partial = header and stream.seekable
        self.send_response(206 if partial else 200)
        self.send_header("Content-Type", stream.content_type)
        if stream.seekable:
            self.send_header("Accept-Ranges", "bytes")
        if end is not None:
            self.send_header("Content-Length", str(end - start))
        if partial:
            self.send_header("Content-Range", f"bytes {start}-{end - 1}/{stream.size}")
        try:
            self.end_headers()
        except OSError:
            return
        if send_body:
            stream.copy(start, end, self.wfile)

    def log_message(self, *_args):
        pass
