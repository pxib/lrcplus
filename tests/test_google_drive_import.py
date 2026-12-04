from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from io import BytesIO
import json
from pathlib import Path
import sys
from threading import Event, Thread
from time import monotonic, sleep
from types import SimpleNamespace
from urllib.parse import parse_qs, quote, urlsplit
from urllib.request import urlopen
import wave

import pytest
from PySide6.QtCore import QUrl
from PySide6.QtMultimedia import QAudioBufferOutput
from PySide6.QtWidgets import QMainWindow

from core.plugin_api import LRCPlusAPI
from core.plugin_manager import PluginManager
from plugins.community.google_drive import folders
from plugins.community.google_drive import plugin as drive
from plugins.community.google_drive import stream as drive_stream
from plugins.community.google_drive.plugin import audio_filename, download_url
from ui.main_window import Player


def wait_for(qapp, predicate, failure_message):
    deadline = monotonic() + 6
    while not predicate():
        assert monotonic() < deadline, failure_message()
        qapp.processEvents()
        sleep(0.005)


def test_share_link_preserves_resource_key_and_rejects_non_file_links():
    base = "https://drive.google.com"
    for path in ("/file/d/abc-1/view?resourcekey=0-key", "/open?id=abc-1&resourcekey=0-key"):
        url = urlsplit(download_url(base + path).toString())
        query = parse_qs(url.query)
        assert url.hostname == "drive.google.com"
        assert query["id"] == ["abc-1"]
        assert query["resourcekey"] == ["0-key"]
    for url in (base + "/drive/folders/abc", base + ".example.org/file/d/abc/view"):
        with pytest.raises(ValueError):
            download_url(url)


@pytest.mark.parametrize("filename, encoding", [("夜に駆ける 中文 한글.wav", "utf-8"), ("Café.wav", "latin-1")])
def test_drive_filename_preserves_non_ascii_bytes(filename, encoding):
    disposition = f'attachment; filename="{filename}"'.encode(encoding)
    assert audio_filename("application/octet-stream", disposition) == filename


def test_drive_menu_imports_complete_audio_only(qapp, tmp_path, monkeypatch):
    audio = BytesIO()
    with wave.open(audio, "wb") as wav:
        wav.setparams((1, 2, 8000, 0, "NONE", "not compressed"))
        wav.writeframes(b"\0" * 16000)
    payload = audio.getvalue()
    filename = "夜に駆ける 中文 한글.wav"
    release_download = Event()

    class Handler(BaseHTTPRequestHandler):
        def do_GET(self):
            if self.path == "/private":
                self.send_error(403)
                return
            web_page = self.path == "/html"
            self.send_response(200)
            self.send_header("Content-Type", "text/html" if web_page else "application/octet-stream")
            self.send_header(
                "Content-Disposition",
                f"attachment; filename=download.wav; filename*=UTF-8''{quote(filename)}",
            )
            self.send_header("Content-Length", str(6 if web_page else len(payload)))
            self.end_headers()
            if web_page:
                self.wfile.write(b"<html>")
            elif self.path in {"/interrupted", "/cancel"}:
                self.wfile.write(payload[:4096])
                if self.path == "/cancel":
                    release_download.wait(5)
            else:
                self.wfile.write(payload)

    registered = []
    queued = []
    host = QMainWindow()
    host.plugins_menu = host.menuBar().addMenu("Plugins")
    host._register_queue_paths = registered.extend
    host.enqueue_tracks = queued.extend
    manager = PluginManager()
    manager.set_host_window(host)
    plugins_dir = Path(__file__).resolve().parents[1] / "plugins"
    metadata = next(item for item in manager.discover_plugins(plugins_dir) if item["plugin_id"] == "google_drive")
    manager.load_from_file("google_drive", metadata["plugin_dir"] / "plugin.py", metadata)
    manager.emit("app_ready", window=host)
    loaded = manager.plugins["google_drive"]
    module = sys.modules[loaded.module_name]
    folder = tmp_path / "downloads"
    monkeypatch.setattr(module, "DOWNLOAD_FOLDER", folder)

    with ThreadingHTTPServer(("127.0.0.1", 0), Handler) as server:
        worker = Thread(target=server.serve_forever, daemon=True)
        worker.start()
        try:
            host.plugins_menu.actions()[0].trigger()
            dialog = loaded.instance.dialog
            monkeypatch.setattr(module, "download_url", lambda text: QUrl(f"http://127.0.0.1:{server.server_port}/{text}"))
            for mode, message in (("html", "web page"), ("private", "permissions"), ("interrupted", "interrupted")):
                dialog.link.setText(mode)
                dialog.import_button.click()
                wait_for(qapp, lambda: dialog.reply is None, dialog.status.text)
                assert message in dialog.status.text()
                assert not queued and not list(folder.glob("*"))

            dialog.link.setText("html")
            dialog.stream_button.click()
            wait_for(qapp, lambda: dialog.reply is None, dialog.status.text)
            assert "web page" in dialog.status.text()

            dialog.link.setText("cancel")
            dialog.import_button.click()
            wait_for(qapp, lambda: dialog.file is not None, dialog.status.text)
            dialog.reject()
            release_download.set()
            assert not queued and not list(folder.glob("*"))

            dialog.link.setText("audio")
            dialog.import_button.click()
            wait_for(qapp, lambda: dialog.reply is None, dialog.status.text)
            assert len(queued) == 1 and queued == registered
            saved = Path(queued[0])
            assert saved.name == filename
            assert saved.read_bytes() == payload
            assert filename in dialog.status.text()
        finally:
            manager.unload_all()
            host.deleteLater()
            release_download.set()
            server.shutdown()
            worker.join()


def test_drive_stream_resumes_after_truncation_and_can_seek(qapp, tmp_path, monkeypatch):
    audio = BytesIO()
    with wave.open(audio, "wb") as wav:
        wav.setparams((1, 2, 8000, 0, "NONE", "not compressed"))
        wav.writeframes(b"\0" * (8000 * 2 * 180))
    payload = audio.getvalue()
    send_remaining = Event()
    truncate_initial_stream = Event()
    requests = []
    bytes_before_drop = 192 * 1024
    filename = "夜に駆ける 中文 한글"

    class Handler(BaseHTTPRequestHandler):
        def do_GET(self):
            byte_range = self.headers.get("Range")
            requests.append(byte_range)
            start = 0
            end = len(payload) - 1
            if byte_range:
                first, _, last = byte_range.removeprefix("bytes=").partition("-")
                start = int(first)
                end = int(last) if last else end
                self.send_response(206)
                self.send_header("Content-Range", f"bytes {start}-{end}/{len(payload)}")
            else:
                self.send_response(200)
            self.send_header("Accept-Ranges", "bytes")
            self.send_header("Content-Type", "audio/wav")
            self.send_header("Content-Length", str(end - start + 1))
            self.send_header("Content-Disposition", f"attachment; filename*=UTF-8''{quote(filename)}.wav")
            self.end_headers()
            try:
                if start == 0 and end > bytes_before_drop and not truncate_initial_stream.is_set():
                    truncate_initial_stream.set()
                    self.wfile.write(payload[:bytes_before_drop])
                    return
                boundary = min(start + 512 * 1024, end + 1)
                self.wfile.write(payload[start:boundary])
                if boundary <= end and send_remaining.wait(15):
                    self.wfile.write(payload[boundary:end + 1])
            except ConnectionError:
                pass

    folder = tmp_path / "downloads"
    monkeypatch.setattr(drive, "DOWNLOAD_FOLDER", folder)
    manager = PluginManager()
    window = Player(plugin_manager=manager)
    manager.set_host_window(window)
    original = tmp_path / "queued.wav"
    window.playlist = [original]
    monkeypatch.setattr(window, "_audio_output_unavailable", False)
    player = window.media_player
    output = QAudioBufferOutput(window)
    player.setAudioBufferOutput(output)
    decoded = []
    output.audioBufferReceived.connect(lambda buffer: decoded.append(buffer.byteCount()))
    with ThreadingHTTPServer(("127.0.0.1", 0), Handler) as server:
        worker = Thread(target=server.serve_forever, daemon=True)
        worker.start()
        url = QUrl(f"http://127.0.0.1:{server.server_port}/audio.wav")
        monkeypatch.setattr(drive, "download_url", lambda _: url)
        dialog = drive.DriveImportDialog(LRCPlusAPI(manager, "google_drive"), window)
        try:
            dialog.show()
            dialog.stream_button.click()
            wait_for(qapp, lambda: any(decoded), player.errorString)
            wait_for(qapp, lambda: f"bytes={bytes_before_drop}-{len(payload) - 1}" in requests, player.errorString)
            assert requests[0] == "bytes=0-0"
            assert player.source() == QUrl(dialog.stream.url)
            assert window.network_source_label.text() == filename
            assert window.playlist == [original]
            assert not folder.exists()
            assert not dialog.isVisible()
            assert window.seek_slider.isEnabled()
            send_remaining.set()
            player.setPosition(120_000)
            wait_for(qapp, lambda: player.position() >= 120_000, player.errorString)
        finally:
            send_remaining.set()
            window.close()
            dialog.shutdown()
            window.deleteLater()
            server.shutdown()
            worker.join()


def test_drive_reassembles_short_ranges_across_repeated_disconnects(monkeypatch):
    payload = bytes(range(251)) * 3137
    window_size = 256 * 1024
    server_cap = 128 * 1024
    disconnects = []
    requested_lengths = []
    monkeypatch.setattr(drive_stream, "RANGE_SIZE", window_size)

    class Handler(BaseHTTPRequestHandler):
        def do_GET(self):
            start, end = map(int, self.headers["Range"].removeprefix("bytes=").split("-"))
            requested_lengths.append(end - start + 1)
            end = min(end, (start // server_cap + 1) * server_cap - 1)
            self.send_response(206)
            self.send_header("Content-Type", "audio/flac")
            self.send_header("Content-Range", f"bytes {start}-{end}/{len(payload)}")
            self.send_header("Content-Length", str(end - start + 1))
            self.end_headers()
            if start % server_cap == 0 and end - start >= 65536:
                disconnects.append(start)
                end = start + 65535
            self.wfile.write(payload[start:end + 1])

    with ThreadingHTTPServer(("127.0.0.1", 0), Handler) as server:
        worker = Thread(target=server.serve_forever, daemon=True)
        worker.start()
        relay = drive_stream.DriveStream(
            f"http://127.0.0.1:{server.server_port}/track.flac", ".flac", "audio/flac",
            f"bytes 0-0/{len(payload)}", "1", "",
        )
        try:
            with urlopen(relay.url, timeout=8) as response:
                assert response.read() == payload
            assert len(disconnects) >= 4
            assert max(requested_lengths) == window_size
        finally:
            relay.close()
            server.shutdown()
            worker.join()


def test_public_folder_lists_pages_and_imports_the_selected_track(qapp, tmp_path, monkeypatch):
    folder_link = "https://drive.google.com/drive/u/0/folders/album-1?resourcekey=0-folder"
    assert folders.parse_folder_link(folder_link) == ("album-1", "0-folder")
    assert folders.parse_folder_link(folder_link.replace("drive.google.com", "drive.google.com.invalid")) is None
    assert folders.parse_folder_link(folder_link.replace("0-folder", "extra%2Fheader")) is None
    first = {"id": "song-1", "name": "01. Opening.wav", "mimeType": "audio/wav"}
    filename = "02. 孤独月.wav"
    second = {"id": "song-2", "name": filename, "resourceKey": "0-track", "mimeType": "application/octet-stream"}
    listed = []
    downloads = []
    queued = []
    audio = BytesIO()
    with wave.open(audio, "wb") as wav:
        wav.setparams((1, 2, 8000, 0, "NONE", "not compressed"))
        wav.writeframes(b"\0" * 1600)
    payload = audio.getvalue()

    class Handler(BaseHTTPRequestHandler):
        def do_GET(self):
            url = urlsplit(self.path)
            query = parse_qs(url.query)
            if url.path == "/files":
                listed.append((query, self.headers.get("X-Goog-Api-Key"), self.headers.get("X-Goog-Drive-Resource-Keys")))
                data = {"files": [first, second]} if "pageToken" in query else {
                    "files": [
                        first,
                        {"id": "bad", "name": "Restricted.mp3", "capabilities": {"canDownload": False}},
                        {"id": "image", "name": "Cover.jpg", "mimeType": "image/jpeg"},
                    ],
                    "nextPageToken": "page-2",
                }
                body = json.dumps(data, ensure_ascii=False).encode("utf-8")
                self.send_response(200)
                self.send_header("Content-Type", "application/json")
            else:
                downloads.append(query)
                body = payload
                self.send_response(200)
                self.send_header("Content-Type", "audio/wav")
                self.send_header("Content-Disposition", f"attachment; filename*=UTF-8''{quote(filename)}")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)

    with ThreadingHTTPServer(("127.0.0.1", 0), Handler) as server:
        worker = Thread(target=server.serve_forever, daemon=True)
        worker.start()
        origin = f"http://127.0.0.1:{server.server_port}"
        monkeypatch.setattr(folders, "FILES_API", origin + "/files")
        monkeypatch.setattr(drive, "DOWNLOAD_FOLDER", tmp_path / "downloads")
        monkeypatch.setattr(drive, "download_url", lambda link: QUrl(origin + "/uc?" + urlsplit(download_url(link).toString()).query))
        api = SimpleNamespace(import_audio_files=lambda files, *, add_to_queue: queued.extend(files))
        dialog = drive.DriveImportDialog(api, None)
        try:
            dialog.show()
            dialog.link.setText(folder_link)
            browser = dialog.folder_browser
            assert browser.isVisible() and not dialog.stream_button.isEnabled()
            browser.browse_button.click()
            assert "API key" in browser.status.text()
            assert not listed
            browser.key.setText("test-key")
            browser.browse_button.click()
            wait_for(qapp, lambda: browser.reply is None, browser.status.text)
            assert [browser.tracks.item(row).text() for row in range(browser.tracks.count())] == [first["name"], filename]
            assert len(listed) == 2 and listed[1][0]["pageToken"] == ["page-2"]
            for query, key, resource_key in listed:
                assert query["q"] == ["'album-1' in parents and trashed = false"]
                assert key == "test-key" and "key" not in query
                assert resource_key == "album-1/0-folder"
            assert dialog.stream_button.isEnabled()
            browser.tracks.setCurrentRow(1)
            dialog.import_button.click()
            wait_for(qapp, lambda: dialog.reply is None, dialog.status.text)
            assert downloads[0]["id"] == ["song-2"]
            assert downloads[0]["resourcekey"] == ["0-track"]
            assert len(queued) == 1 and Path(queued[0]).name == filename
            assert Path(queued[0]).read_bytes() == payload
            dialog.link.setText("https://drive.google.com/file/d/song-1/view")
            assert not browser.isVisible() and not browser.tracks.count()
            assert dialog.stream_button.isEnabled()
        finally:
            dialog.shutdown()
            dialog.deleteLater()
            server.shutdown()
            worker.join()
