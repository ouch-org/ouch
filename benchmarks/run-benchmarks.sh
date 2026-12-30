#!/usr/bin/env bash
#
# Run from benchmarks/ after setup-benchmarks.sh. Use rust for plain tar
# and compiler for every compressed format. Keep each tool's defaults.

set -e

# Only clean up files created by this run. Refuse to reuse an existing directory.
work=.ouch-bench
mkdir "$work"
trap 'rm -rf "$work"' EXIT
reports=()

function benchmark() {
    local format=$1 input=$2
    local name=${format//./_}
    local archive="$work/archive.$format" output="$work/output"
    local compress decompress

    case "$format" in
        tar|tar.*)
            # GNU tar passes -d to the same compressor when extracting.
            local tar_cmd="tar${3:+ -I $3}"
            compress="$tar_cmd -cvf $archive $input"
            decompress="$tar_cmd -xvf $archive -C $output"
            ;;
        zip)
            compress="zip -r $archive $input"
            decompress="unzip $archive -d $output"
            ;;
        7z)
            compress="7z a $archive $input"
            decompress="7z x $archive -o$output"
            ;;
    esac

    hyperfine --warmup 4 --export-markdown "${name}_compression.md" \
        --prepare "rm -f $archive" \
        "ouch compress $input $archive" \
        "$compress"

    # Give both readers the same ouch archive and an empty directory.
    rm -f "$archive"
    ouch compress "$input" "$archive" > /dev/null
    hyperfine --warmup 4 --export-markdown "${name}_decompression.md" \
        --prepare "rm -rf $output && mkdir $output" \
        "ouch decompress $archive --dir $output" \
        "$decompress"

    reports+=("${name}_compression.md" "${name}_decompression.md")
}

benchmark tar rust
benchmark tar.gz compiler gzip
benchmark zip compiler
benchmark tar.xz compiler xz
benchmark tar.bz2 compiler bzip2
benchmark tar.zst compiler zstd
benchmark 7z compiler
benchmark tar.lz4 compiler lz4

for report in "${reports[@]}"; do
    cat "$report"
    echo
done > results.md

echo
echo "check results at results.md"
