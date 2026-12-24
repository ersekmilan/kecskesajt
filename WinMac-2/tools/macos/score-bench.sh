#!/bin/sh
# Scores the 5 s windows of a bench log: min, p5, p10, median, mean and the share of windows at 20, 25 and 30 fps.
#   tools/macos/score-bench.sh [--buckets] [--detail] <bench log>...
#   BUCKETS=1 (or --buckets) also summarizes ms buckets (frame/gpu/cpu_gap/upload/present/unmap/worst,
#             plus WINMAC_METAL_STATS Rust phases/percentiles and WINMAC_METAL_CPU_TIMES bridge stats when present).
#   DETAIL=1  (or --detail)  prints the bucket summary and every 5 s window.
set -eu
LC_ALL=C; export LC_ALL
buckets="${BUCKETS:-}"
detail="${DETAIL:-}"
while [ "$#" -gt 0 ]; do
  case "$1" in
    --buckets) buckets=1; shift ;;
    --detail)  detail=1; shift ;;
    --)        shift; break ;;
    *)         break ;;
  esac
done
for log in "$@"; do
  LC_ALL=C awk -v name="$(basename "$log")" -v buckets="$buckets" -v detail="$detail" '
    function median(arr, count,    i, j, v, s) {
      if (count <= 0) return 0
      for (i = 1; i <= count; i++) s[i] = arr[i]
      for (i = 2; i <= count; i++) {
        v = s[i]; j = i - 1
        while (j > 0 && s[j] > v) { s[j + 1] = s[j]; j-- }
        s[j + 1] = v
      }
      return (count % 2) ? s[(count + 1) / 2] : (s[count / 2] + s[count / 2 + 1]) / 2
    }
    function mean(arr, count,    i, tot) {
      if (count <= 0) return 0
      tot = 0
      for (i = 1; i <= count; i++) tot += arr[i]
      return tot / count
    }
    {
      gsub(/\033\[[0-9;]*m/, "")
    }
    /metal frame summary/ {
      delete kv
      for (k = 1; k <= NF; k++) {
        if (index($k, "=") > 0) {
          split($k, p, "=")
          kv[p[1]] = p[2]
        }
      }
      if (!("fps" in kv) || !("frame_ms" in kv) || !("gpu_ms" in kv)) next
      n++
      f[n] = kv["fps"] + 0
      fm[n] = kv["frame_ms"] + 0
      g[n] = kv["gpu_ms"] + 0
      cg = fm[n] - g[n]; if (cg < 0) cg = 0
      cgap[n] = cg
      up[n] = ("upload_ms" in kv) ? kv["upload_ms"] + 0 : 0
      pr[n] = ("present_ms" in kv) ? kv["present_ms"] + 0 : 0
      uw[n] = ("unmap_wait_ms" in kv) ? kv["unmap_wait_ms"] + 0 : 0
      uw_waits += ("unmap_waits" in kv) ? kv["unmap_waits"] + 0 : 0
      wm[n] = ("worst_ms" in kv) ? kv["worst_ms"] + 0 : 0
      if (wm[n] > wm_max) wm_max = wm[n]
      hitches_tot += ("hitches" in kv) ? kv["hitches"] + 0 : 0
      ge = ("gpu_errors" in kv) ? kv["gpu_errors"] + 0 : 0
      if (ge > gpu_err_max) gpu_err_max = ge
      sum_fps += f[n]
      if ("frame" in kv) frame_to_idx[kv["frame"]] = n
      next
    }
    /texture copy-back \(WINMAC_TEXTURE_BACK\):/ {
      for (k = 2; k <= NF; k++) {
        if ($k == "ms/frame") {
          tb_sum += $(k - 1) + 0
          tb_n++
          break
        }
      }
      next
    }
    /metal cpu breakdown/ {
      delete kv
      for (k = 1; k <= NF; k++) {
        if (index($k, "=") > 0) {
          split($k, p, "=")
          kv[p[1]] = p[2]
        }
      }
      if (!("sync_ms" in kv)) next
      cn++
      c_exec += kv["exec"] + 0
      c_bm += kv["bitmap_ms"] + 0
      c_sync += kv["sync_ms"] + 0
      c_sub += kv["sub_ms"] + 0
      c_shadow += kv["shadow_ms"] + 0
      c_upf += kv["up_full_ms"] + 0
      c_upu += kv["up_un_ms"] + 0
      c_res += kv["resolve_ms"] + 0
      c_comp += kv["comp_ms"] + 0
      c_reap += kv["reap_ms"] + 0
      c_subw += kv["sub_wait_ms"] + 0
      c_prw += kv["present_wait_ms"] + 0
      p50_a[cn] = kv["p50_ms"] + 0
      p95_a[cn] = kv["p95_ms"] + 0
      p99_a[cn] = kv["p99_ms"] + 0
      mx = kv["max_ms"] + 0
      if (mx > ft_max) ft_max = mx
      over100_tot += kv["over_100ms"] + 0
      if ("frame" in kv && (kv["frame"] in frame_to_idx)) {
        idx = frame_to_idx[kv["frame"]]
        w_has_cpu[idx] = 1
        w_p95[idx] = kv["p95_ms"] + 0
        w_sync[idx] = kv["sync_ms"] + 0
        w_res[idx] = kv["resolve_ms"] + 0
      }
      next
    }
    /winmac_metal: cpu in calls \(5 s\):/ {
      bn++
      m = split($0, sec, "|")
      # Section 1: per-call CPU sums (ms)
      nt = split(sec[1], tok, /[ \t]+/)
      for (k = 1; k < nt; k++) {
        if (tok[k] == "submit")   b_submit   += tok[k + 1] + 0
        else if (tok[k] == "present")  b_present  += tok[k + 1] + 0
        else if (tok[k] == "(wait")    b_wait     += tok[k + 1] + 0
        else if (tok[k] == "wrap")     b_wrap     += tok[k + 1] + 0
        else if (tok[k] == "release")  b_release  += tok[k + 1] + 0
        else if (tok[k] == "resident") b_resident += tok[k + 1] + 0
      }
      for (si = 2; si <= m; si++) {
        if (index(sec[si], "residency:") > 0) {
          nt = split(sec[si], tok, /[ \t]+/)
          for (k = 1; k < nt; k++) {
            if (tok[k] == "lock" && k + 2 <= nt && tok[k + 1] == "wait") b_res_lock += tok[k + 2] + 0
            else if (tok[k] == "bg" && k + 2 <= nt && tok[k + 1] == "commit") b_res_bg += tok[k + 2] + 0
            else if (tok[k] == "commit" && (k == 1 || tok[k - 1] != "bg")) b_res_commit += tok[k + 1] + 0
          }
        } else if (index(sec[si], "gpu busy") > 0) {
          nt = split(sec[si], tok, /[ \t]+/)
          for (k = 1; k < nt; k++) {
            if (tok[k] == "busy") b_gpu_busy += tok[k + 1] + 0
            else if (tok[k] == "idle") b_gpu_idle += tok[k + 1] + 0
            else if (tok[k] == "(gaps>1ms") b_gpu_gaps += tok[k + 1] + 0
            else if (tok[k] == "(before" && k + 2 <= nt && tok[k + 1] == "commit") b_before_commit += tok[k + 2] + 0
          }
        }
      }
      next
    }
    END {
      if (!n) { print name ": no data"; exit }
      for (i = 1; i <= n; i++) s[i] = f[i]
      for (i = 2; i <= n; i++) { v = s[i]; j = i - 1; while (j > 0 && s[j] > v) { s[j + 1] = s[j]; j-- } s[j + 1] = v }
      for (i = 1; i <= n; i++) { if (f[i] >= 20) a++; if (f[i] >= 25) b++; if (f[i] >= 30) c++ }
      med = (n % 2) ? s[(n + 1) / 2] : (s[n / 2] + s[n / 2 + 1]) / 2
      printf "%s: n=%d min=%.1f p5=%.1f p10=%.1f med=%.1f mean=%.1f >=20:%.0f%% >=25:%.0f%% >=30:%.0f%%\n", name, n, s[1], s[int(n * .05) + 1], s[int(n * .1) + 1], med, sum_fps / n, 100 * a / n, 100 * b / n, 100 * c / n
      if (buckets || detail) {
        tb_str = (tb_n > 0) ? sprintf(" texback=%.2f", tb_sum / tb_n) : ""
        printf "  buckets (ms/frame): frame med/mean=%.1f/%.1f gpu med/mean=%.1f/%.1f cpu_gap med/mean=%.1f/%.1f upload=%.2f present=%.2f unmap_wait=%.2f (%d waits) worst med/max=%.0f/%.0f hitches=%d gpu_errors=%d%s\n", median(fm, n), mean(fm, n), median(g, n), mean(g, n), median(cgap, n), mean(cgap, n), mean(up, n), mean(pr, n), mean(uw, n), uw_waits, median(wm, n), wm_max, hitches_tot, gpu_err_max, tb_str
        if (cn > 0) {
          printf "  rust cpu (ms/frame, WINMAC_METAL_STATS): exec=%.1f sync=%.2f sub=%.2f shadow=%.2f bitmap=%.2f up_full=%.2f up_un=%.2f resolve=%.2f comp=%.2f reap=%.2f sub_wait=%.2f present_wait=%.2f\n", c_exec / cn, c_sync / cn, c_sub / cn, c_shadow / cn, c_bm / cn, c_upf / cn, c_upu / cn, c_res / cn, c_comp / cn, c_reap / cn, c_subw / cn, c_prw / cn
          printf "  frame times (WINMAC_METAL_STATS): p50 med=%.1f p95 med=%.1f p99 med=%.1f max=%.1f over_100ms=%d\n", median(p50_a, cn), median(p95_a, cn), median(p99_a, cn), ft_max, over100_tot
        }
        if (bn > 0) {
          printf "  bridge (mean ms/5s, WINMAC_METAL_CPU_TIMES): gpu_busy=%.0f idle=%.0f gaps>1ms=%.0f before_commit=%.0f | submit=%.0f present=%.0f wait=%.0f wrap=%.0f release=%.0f resident=%.0f | res_commit=%.0f res_lock=%.0f res_bg=%.0f\n", b_gpu_busy / bn, b_gpu_idle / bn, b_gpu_gaps / bn, b_before_commit / bn, b_submit / bn, b_present / bn, b_wait / bn, b_wrap / bn, b_release / bn, b_resident / bn, b_res_commit / bn, b_res_lock / bn, b_res_bg / bn
        }
      }
      if (detail) {
        for (i = 1; i <= n; i++) {
          extra = w_has_cpu[i] ? sprintf("  p95=%.1f sync=%.2f resolve=%.2f", w_p95[i], w_sync[i], w_res[i]) : ""
          printf "  %d s  %.2f fps  frame %.1f ms  gpu %.1f ms  cpu~ %.1f ms  upload %.1f ms  present %.2f ms  unmap %.0f ms  worst %.0f ms%s\n", i * 5, f[i], fm[i], g[i], cgap[i], up[i], pr[i], uw[i], wm[i], extra
        }
      }
    }' "$log"
done
