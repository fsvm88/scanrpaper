# Glossary

> **Contents:** Terminology used across scanrpaper's docs and code — SANE concepts, document-format terms, gscan2pdf-specific vocabulary.
> **When to read:** Encountering an unfamiliar term in another doc; naming a new concept (define it here first).

Terms are listed alphabetically. Define a new term here before using it elsewhere; link to it with `` `[term](glossary.md#term)` ``.

## ADF

Automatic Document Feeder — a scanner attachment that feeds multiple sheets through one at a time, as opposed to a flatbed (one page at a time, manually placed). SANE exposes ADF as a scan source option; may support simplex (one side) or duplex (both sides).

## Deskew

Detecting and correcting the small rotation angle a scanned page ends up at (paper fed slightly crooked) so text lines are horizontal. A standard cleanup step before OCR, since OCR accuracy drops sharply on skewed text.

## DjVu

A compressed document image format specialized for scanned pages (separates foreground text mask from background image, compresses each differently) — smaller than PDF for the same visual quality on scanned text documents. gscan2pdf supports it as an export target alongside PDF.

## gscan2pdf

The Perl/Gtk3 application this project is a Rust rewrite of. Debian package name `scantpaper`. See `vision.md` for the relationship between the two projects.

## libcosmic

The Rust UI toolkit (built on [iced](https://github.com/iced-rs/iced)) behind the COSMIC desktop environment (Pop!_OS). scanrpaper's UI layer. See `tech-stack.md`.

## OCR

Optical Character Recognition — extracting machine-readable text from a scanned image, used to produce the searchable text layer embedded in exported PDFs. gscan2pdf's default engine is tesseract; scanrpaper follows suit (see `tech-stack.md`).

## SANE

Scanner Access Now Easy — the standard Linux/Unix API and daemon architecture for talking to scanner hardware. Both gscan2pdf and scanrpaper are SANE *frontends*; neither talks to scanner hardware/drivers directly. A SANE *backend* is the driver for a specific scanner model/family.

## Threshold

An image operation that converts a grayscale/color scan to pure black-and-white by a cutoff value — reduces file size and can improve OCR accuracy on text-only pages, at the cost of losing grayscale/color detail (photos, shaded diagrams).

## unpaper

A standalone tool (and the operation it popularized) for cleaning scanned page images before OCR: removing black borders, correcting skew, removing dark edges from books scanned on a flatbed. gscan2pdf shells out to it optionally; scanrpaper's equivalent is TBD (see `tech-stack.md`).
