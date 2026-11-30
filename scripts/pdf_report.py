#!/usr/bin/env python3
"""Minimal zero-dependency PDF 1.4 report writer for OpenTopoMosaic Python tools.

Generates crisp A4 Helvetica reports with metadata boxes, section headings,
alternating-row tables, and page footers using only Python's standard library.
"""
from __future__ import annotations

import datetime
import pathlib
from typing import Iterable, Sequence

PW = 595.28  # A4 width in pt
PH = 841.89  # A4 height in pt
M = 42.52    # 15 mm margin


def _ascii(text: object) -> str:
    s = str(text if text is not None else "")
    repl = {"—": "-", "–": "-", "’": "'", "‘": "'", "“": '"', "”": '"', "×": "x", "′": "'", "″": '"'}
    out = []
    for ch in s:
        if ch in repl:
            out.append(repl[ch])
        elif 32 <= ord(ch) <= 126:
            out.append(ch)
        elif ch in "\t\n\r":
            out.append(" ")
        else:
            out.append("?")
    return "".join(out)


def _pdf_str(s: object) -> str:
    return "(" + _ascii(s).replace("\\", "\\\\").replace("(", "\\(").replace(")", "\\)") + ")"


class PdfReport:
    """Multi-page A4 Helvetica report builder."""

    def __init__(self, title: str, subtitle: str = "", tool: str = "histopo") -> None:
        self.title = _ascii(title)
        self.tool = _ascii(tool)
        self.ts = datetime.datetime.now(datetime.timezone.utc).strftime("%Y-%m-%d %H:%M UTC")
        self.pages: list[list[str]] = []
        self.y = PH - M
        self._new_page()
        self.line(self.title, size=17.0, bold=True)
        if subtitle:
            self.line(subtitle, size=8.5, bold=False, color=(0.35, 0.35, 0.38))
        self.gap(6.0)

    def _cur(self) -> list[str]:
        return self.pages[-1]

    def _new_page(self) -> None:
        self.pages.append([])
        self.y = PH - M

    def _ensure(self, h: float) -> None:
        if self.y - h < M + 14.0:
            self._new_page()

    def _text(self, text: str, x: float, y: float, size: float, bold: bool = False, color: tuple[float, float, float] = (0.0, 0.0, 0.0)) -> None:
        font = "F2" if bold else "F1"
        r, g, b = color
        self._cur().append(f"BT {r:.2f} {g:.2f} {b:.2f} rg /{font} {size:.1f} Tf {x:.2f} {y:.2f} Td {_pdf_str(text)} Tj ET")

    def _rect(self, x: float, y: float, w: float, h: float, fill: tuple[float, float, float] | None = None, stroke: tuple[float, float, float] | None = None) -> None:
        parts = []
        if fill is not None:
            parts.append(f"{fill[0]:.2f} {fill[1]:.2f} {fill[2]:.2f} rg")
        if stroke is not None:
            parts.append(f"{stroke[0]:.2f} {stroke[1]:.2f} {stroke[2]:.2f} RG 0.5 w")
        op = "B" if (fill is not None and stroke is not None) else ("f" if fill is not None else "S")
        parts.append(f"{x:.2f} {y:.2f} {w:.2f} {h:.2f} re {op}")
        self._cur().append(" ".join(parts))

    def gap(self, pt: float = 6.0) -> None:
        self.y -= pt

    def line(self, text: str, size: float = 9.0, bold: bool = False, color: tuple[float, float, float] = (0.0, 0.0, 0.0)) -> None:
        s = _ascii(text)
        max_chars = max(20, int((PW - 2 * M) / (size * 0.52)))
        words = s.split(" ")
        lines: list[str] = []
        buf = ""
        for w in words:
            if not buf:
                buf = w
            elif len(buf) + 1 + len(w) <= max_chars:
                buf += " " + w
            else:
                lines.append(buf)
                buf = w
        if buf:
            lines.append(buf)
        h = size * 1.45
        for ln in lines or [""]:
            self._ensure(h)
            self.y -= h
            self._text(ln, M, self.y, size, bold=bold, color=color)

    def heading(self, title: str) -> None:
        self._ensure(28.0)
        self.y -= 6.0
        self.line(title, size=12.5, bold=True)
        self.y -= 2.0

    def facts(self, items: Sequence[tuple[str, object]]) -> None:
        if not items:
            return
        rows = (len(items) + 1) // 2
        row_h = 16.0
        h = rows * row_h + 10.0
        self._ensure(h + 4.0)
        top = self.y - 2.0
        self._rect(M, top - h, PW - 2 * M, h, fill=(0.95, 0.96, 0.98), stroke=(0.80, 0.83, 0.88))
        col_w = (PW - 2 * M) / 2.0
        for idx, (k, v) in enumerate(items):
            col, row = idx // rows, idx % rows
            x = M + 8.0 + col * col_w
            y = top - 14.0 - row * row_h
            ks = _ascii(k)[:22]
            vs = _ascii(v)[:34]
            self._text(ks, x, y, 7.5, bold=False, color=(0.30, 0.33, 0.38))
            self._text(vs, x + 92.0, y, 8.5, bold=True)
        self.y = top - h - 6.0

    def table(self, headers: Sequence[str], widths_ratio: Sequence[float], rows: Iterable[Sequence[object]], size: float = 7.5) -> None:
        rows_list = [list(r) for r in rows]
        if not rows_list:
            return
        total_r = sum(widths_ratio) or 1.0
        usable = PW - 2 * M
        widths = [usable * (w / total_r) for w in widths_ratio]
        row_h = size * 1.65

        def clip(val: object, w: float) -> str:
            txt = _ascii(val)
            cap = max(2, int((w - 6.0) / (size * 0.52)))
            return (txt[: cap - 1] + "~") if len(txt) > cap else txt

        def draw_hdr() -> None:
            self._ensure(row_h * 2.2)
            self.y -= row_h
            self._rect(M, self.y - 3.0, usable, row_h, fill=(0.90, 0.91, 0.93))
            x = M + 3.0
            for h_txt, w in zip(headers, widths):
                self._text(clip(h_txt, w), x, self.y, size, bold=True)
                x += w

        draw_hdr()
        for idx, row in enumerate(rows_list):
            if self.y - row_h < M + 14.0:
                self._new_page()
                draw_hdr()
            self.y -= row_h
            if idx % 2 == 1:
                self._rect(M, self.y - 3.0, usable, row_h, fill=(0.97, 0.97, 0.98))
            x = M + 3.0
            for val, w in zip(row, widths):
                self._text(clip(val, w), x, self.y, size, bold=False)
                x += w
        self.y -= 6.0

    def render_bytes(self) -> bytes:
        n_pages = len(self.pages)
        # Object numbering: 1=Catalog, 2=Pages, 3=Helvetica, 4=Helvetica-Bold,
        # then pairs (page_obj, content_obj) starting at 5.
        objs: list[bytes] = []
        kids = " ".join(f"{5 + i * 2} 0 R" for i in range(n_pages))
        objs.append(b"<< /Type /Catalog /Pages 2 0 R >>")
        objs.append(f"<< /Type /Pages /Kids [ {kids} ] /Count {n_pages} >>".encode("ascii"))
        objs.append(b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>")
        objs.append(b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica-Bold >>")

        for idx, ops in enumerate(self.pages):
            footer = f"BT 0.45 0.45 0.48 rg /F1 7.0 Tf {M:.2f} 22.00 Td {_pdf_str(f'{self.tool}  |  {self.ts}  -  page {idx + 1}/{n_pages}')} Tj ET"
            stream = ("\n".join([*ops, footer]) + "\n").encode("latin1")
            page_id = 5 + idx * 2
            cont_id = page_id + 1
            objs.append(
                f"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {PW:.2f} {PH:.2f}] "
                f"/Resources << /Font << /F1 3 0 R /F2 4 0 R >> >> /Contents {cont_id} 0 R >>".encode("ascii")
            )
            objs.append(f"<< /Length {len(stream)} >>\nstream\n".encode("ascii") + stream + b"endstream")

        out = bytearray(b"%PDF-1.4\n%\xe2\xe3\xcf\xd3\n")
        offsets = [0]
        for i, body in enumerate(objs, start=1):
            offsets.append(len(out))
            out.extend(f"{i} 0 obj\n".encode("ascii"))
            out.extend(body)
            out.extend(b"\nendobj\n")
        xref_pos = len(out)
        out.extend(f"xref\n0 {len(objs) + 1}\n0000000000 65535 f \n".encode("ascii"))
        for off in offsets[1:]:
            out.extend(f"{off:010d} 00000 n \n".encode("ascii"))
        out.extend(f"trailer\n<< /Size {len(objs) + 1} /Root 1 0 R >>\nstartxref\n{xref_pos}\n%%EOF\n".encode("ascii"))
        return bytes(out)

    def save(self, path: str | pathlib.Path) -> pathlib.Path:
        p = pathlib.Path(path).expanduser()
        p.parent.mkdir(parents=True, exist_ok=True)
        tmp = p.with_suffix(p.suffix + ".tmp")
        tmp.write_bytes(self.render_bytes())
        tmp.replace(p)
        return p
