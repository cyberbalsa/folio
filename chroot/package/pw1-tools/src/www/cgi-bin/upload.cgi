#!/bin/sh
# BusyBox httpd CGI endpoint for listing and uploading Folio books and notes.
set -eu

MAX_BYTES=33554432
KINDLE_BOOKS="${FOLIO_KINDLE_BOOKS:-/mnt/kindle-books}"
LOCAL_BOOKS="${FOLIO_LOCAL_BOOKS:-/root/.local/share/folio/books}"
NOTES_DIR="${FOLIO_NOTES_DIR:-/root/.local/share/folio/notes}"

json_escape() {
    awk 'BEGIN {
        s = ARGV[1]
        gsub(/\\/, "\\\\", s)
        gsub(/"/, "\\\"", s)
        gsub(/[\001-\037]/, "", s)
        printf "%s", s
        exit
    }' "$1"
}

respond_json() {
    printf 'Status: %s\r\nContent-Type: application/json; charset=utf-8\r\nCache-Control: no-store\r\n\r\n%s\n' "$1" "$2"
    exit 0
}

kindle_books_ready() {
    [ -d "$KINDLE_BOOKS" ] && [ -w "$KINDLE_BOOKS" ] && {
        [ -n "${FOLIO_KINDLE_BOOKS:-}" ] || mountpoint -q "$KINDLE_BOOKS" 2>/dev/null
    }
}

active_books_dir() {
    if kindle_books_ready; then
        printf '%s' "$KINDLE_BOOKS"
    else
        printf '%s' "$LOCAL_BOOKS"
    fi
}

list_entries() {
    dir="$1"
    kind="$2"
    source_tag="$3"
    [ -d "$dir" ] || return 0
    for f in "$dir"/*; do
        [ -f "$f" ] || continue
        base=$(basename -- "$f")
        ext=$(printf '%s' "${base##*.}" | tr 'A-Z' 'a-z')
        case "$kind:$ext" in
            book:epub|book:pdf|book:txt|book:cbz|note:md|note:txt) ;;
            *) continue ;;
        esac
        size=$(stat -c %s "$f" 2>/dev/null || echo 0)
        esc=$(json_escape "$base")
        printf '{"name":"%s","size":%s,"source":"%s"}\n' "$esc" "$size" "$source_tag"
    done
}

join_json_array() {
    awk 'BEGIN { printf "[" } NR > 1 { printf "," } { printf "%s", $0 } END { printf "]" }'
}

handle_get() {
    books_json=$(
        {
            if kindle_books_ready; then
                list_entries "$KINDLE_BOOKS" book kindle
            fi
            list_entries "$LOCAL_BOOKS" book local
        } | join_json_array
    )
    notes_json=$(list_entries "$NOTES_DIR" note notes | join_json_array)
    dest_esc=$(json_escape "$(active_books_dir)")
    respond_json "200 OK" "{\"ok\":true,\"books_dir\":\"$dest_esc\",\"books\":$books_json,\"notes\":$notes_json}"
}

handle_post() {
    raw_name=""
    target=""
    old_ifs="$IFS"
    set -f
    IFS='&'
    for pair in ${QUERY_STRING:-}; do
        case "$pair" in
            name=*) raw_name="${pair#name=}" ;;
            target=*) target="${pair#target=}" ;;
        esac
    done
    IFS="$old_ifs"
    set +f

    if [ -z "$raw_name" ]; then
        respond_json "400 Bad Request" '{"ok":false,"error":"Missing filename parameter"}'
    fi

    decoded=$(busybox httpd -d "$raw_name" 2>/dev/null || true)
    case "$decoded" in
        ''|*..*|*/*|*\\*|*'
'*|*'	'*)
            respond_json "400 Bad Request" '{"ok":false,"error":"Invalid filename"}'
            ;;
    esac

    base=$(basename -- "$decoded")
    clean=$(printf '%s' "$base" | tr -c 'A-Za-z0-9._ -' '_')

    # Reject hidden files, traversal sequences, empty stems, or overlong names.
    case "$clean" in
        ''|.*|-*|' '*|*..*|*[!A-Za-z0-9._\ -]*)
            respond_json "400 Bad Request" '{"ok":false,"error":"Invalid filename characters"}'
            ;;
    esac
    if [ "${#clean}" -gt 128 ]; then
        respond_json "400 Bad Request" '{"ok":false,"error":"Filename too long"}'
    fi
    case "$clean" in
        *.*) ;;
        *) respond_json "400 Bad Request" '{"ok":false,"error":"File extension required"}' ;;
    esac

    stem="${clean%.*}"
    ext=$(printf '%s' "${clean##*.}" | tr 'A-Z' 'a-z')
    if [ -z "$stem" ]; then
        respond_json "400 Bad Request" '{"ok":false,"error":"Invalid filename"}'
    fi

    case "$ext" in
        epub|pdf|cbz)
            dest=$(active_books_dir)
            kind="book"
            ;;
        md)
            dest="$NOTES_DIR"
            kind="note"
            ;;
        txt)
            if [ "$target" = "note" ]; then
                dest="$NOTES_DIR"
                kind="note"
            else
                dest=$(active_books_dir)
                kind="book"
            fi
            ;;
        *)
            respond_json "400 Bad Request" '{"ok":false,"error":"Only .epub, .pdf, .txt, .cbz, and .md files are allowed"}'
            ;;
    esac

    clen="${CONTENT_LENGTH:-}"
    case "$clen" in
        ''|0|*[!0-9]*)
            respond_json "400 Bad Request" '{"ok":false,"error":"Missing or empty upload body"}'
            ;;
    esac
    if [ "$clen" -gt "$MAX_BYTES" ]; then
        respond_json "413 Payload Too Large" '{"ok":false,"error":"File exceeds 32 MiB limit"}'
    fi

    mkdir -p "$dest"
    tmp=$(mktemp "$dest/.upload.XXXXXX")
    trap 'rm -f -- "$tmp"' EXIT

    head -c "$clen" >"$tmp"
    actual=$(stat -c %s "$tmp")
    if [ "$actual" -gt "$MAX_BYTES" ]; then
        respond_json "413 Payload Too Large" '{"ok":false,"error":"File exceeds 32 MiB limit"}'
    fi
    if [ "$actual" -eq 0 ] || [ "$actual" -ne "$clen" ]; then
        respond_json "400 Bad Request" '{"ok":false,"error":"Incomplete upload"}'
    fi

    chmod 0644 "$tmp" 2>/dev/null || true
    mv -f -- "$tmp" "$dest/$clean"
    trap - EXIT

    name_esc=$(json_escape "$clean")
    dest_esc=$(json_escape "$dest")
    respond_json "200 OK" "{\"ok\":true,\"name\":\"$name_esc\",\"kind\":\"$kind\",\"size\":$actual,\"dir\":\"$dest_esc\"}"
}

case "${REQUEST_METHOD:-GET}" in
    GET) handle_get ;;
    POST|PUT) handle_post ;;
    *) respond_json "405 Method Not Allowed" '{"ok":false,"error":"Use GET or POST"}' ;;
esac
