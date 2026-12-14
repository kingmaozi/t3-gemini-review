#!/bin/sh
set -eu
[ "$1" = call ]
mkdir -p "$T3_GEMINI_REVIEW_HOME"
cd "$T3_GEMINI_REVIEW_HOME"
tool=$2
arg=$3
id=$(printf '%s' "$arg" | sed -n 's/.*"session":"t3-gemini-review-\([a-zA-Z0-9_-]*\)".*/\1/p')
[ -n "$id" ]
case "$tool" in
    click|type_text|invoke_menu) case "$arg" in *'"delivery_mode":"background"'*) ;; *) exit 32;; esac ;;
    list_windows|get_window_state) case "$arg" in *delivery_mode*) exit 33;; esac ;;
    *) exit 34;;
esac
printf '%s %s %s\n' "$id" "$tool" "$arg" >> calls
case "$tool" in
    list_windows)
        if [ "$MOCK_MODE" = unavailable ]; then echo '{"windows":[]}'; exit; fi
        if [ "$id" != status ]; then
            grep -q "$id" dispatch.lock
            echo "start $id" >> sequence
        fi
        echo '{"structuredContent":{"windows":[{"layer":0,"title":"常规","pid":1,"window_id":1,"width":5000,"height":5000},{"layer":0,"title":"Gemini - Settings","pid":1,"window_id":2,"width":5000,"height":5000},{"layer":2,"title":"Gemini","pid":3,"window_id":3},{"layer":0,"title":"other","pid":42,"window_id":4,"width":5000,"height":5000},{"layer":0,"title":"","pid":42,"window_id":5,"bounds":{"w":40,"h":10}},{"layer":0,"title":"Gemini","pid":42,"window_id":8,"frame":{"width":900,"height":800}}]}}'
        ;;
    get_window_state)
        case "$arg" in *'"window_id":8'*) ;; *) exit 35;; esac
        case "$arg" in
            *stop_button*)
                case "$MOCK_MODE" in
                    missing) row='[9] AXButton id=copy-button';;
                    permission) row='[9] AXButton (允许一次) [id=tab_stop_允许一次]';;
                    bare) case "$arg" in *'|允许|Allow'*) row='[9] AXButton (Allow)' ;; *) exit 40 ;; esac ;;
                    slow) exec sleep 1;;
                    *) row='[119] AXButton (确认对话连接) [id=sidebar.conversation.c_1]\n[120] AXButton (允许一次) [id=sidebar.conversation.c_2]\n[9] AXButton id=stop_button';;
                esac ;;
            *发起新对话*)
                row='[1] AXButton 发起新对话'
                if [ "$MOCK_MODE" = menu ]; then row=''; fi ;;
            *chat-input-mode*)
                model=Neon
                if [ "$MOCK_MODE" = other ]; then model=NeonX; fi
                mode=切换到任务
                if [ -f "switched-$id" ] && [ "$MOCK_MODE" != mode ]; then mode=切换到对话; fi
                row="[2] AXButton id=chat-input-mode-assign $mode\n[3] AXButton id=tab_stop_model_selector $model\n[4] AXTextArea" ;;
            *) row='[5] AXButton id=send_button';;
        esac
        printf '{"result":{"snapshot_id":"s00000001","tree_markdown":"%s"}}\n' "$row" ;;
    invoke_menu)
        case "$arg" in *'"path":["文件","发起新对话"]'*) ;; *) exit 36;; esac
        echo '{}' ;;
    type_text)
        case "$arg" in *@t3-gemini-review*review_get_brief*review_list_files*review_search_code*review_read_file*review_submit_result*|*@t3-gemini-review*review_get_brief*review_list_files*review_search_code*review_read_file*advise_submit_result*allowedPaths*) ;; *) exit 37;; esac
        [ "$MOCK_MODE" != refused ] || { echo '{"effect":"refused"}'; exit; }
        echo '{}' ;;
    click)
        case "$arg" in
            *:1\"*) ;;
            *:2\"*) touch "switched-$id" ;;
            *:5\"*)
                grep -q "$id" dispatch.lock
                echo "end $id" >> sequence
                case "$MOCK_MODE" in
                    pass|menu)
                        printf '{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"review_submit_result","arguments":{"task_id":"%s","verdict":"PASS","summary":"done","blocks":[],"notes":[],"unchecked_scope":["manual"]}}}\n' "$id" | "$MOCK_MCP" | grep -qv isError ;;
                    auditblock)
                        printf '{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"review_submit_result","arguments":{"task_id":"%s","verdict":"BLOCK","summary":"found bug","blocks":[{"file":"src/lib.rs","line":3,"title":"race","trigger":"concurrent","expected":"serial","actual":"race","impact":"corrupt","evidence_type":"static_trace"}],"notes":[{"title":"suspect","detail":"maybe","upgrade_condition":"repro"}],"unchecked_scope":["manual"]}}}\n' "$id" | "$MOCK_MCP" | grep -qv isError ;;
                    plan|patch|forged)
                        grep -q "$id type_text .*advise_submit_result" calls
                        patch=''
                        if [ "$MOCK_MODE" != plan ]; then
                            patch=',"patch":"--- a/src/lib.rs\n+++ b/src/lib.rs\n@@ -1 +1 @@\n-old\n+new\n"'
                        fi
                        if [ "$MOCK_MODE" = forged ]; then
                            printf '{"kind":"advise","task_id":"%s","mode":"patch","plan":[{"file":"src/lib.rs","action":"modify","rationale":"why"}],"summary":"done","invariants":[],"test_cases":[]%s}' "$id" "$patch" > "results/$id.json"
                        else
                            printf '{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"advise_submit_result","arguments":{"task_id":"%s","mode":"%s","summary":"blueprint","plan":[{"file":"src/lib.rs","action":"modify","symbols":["run"],"rationale":"why","key_snippet":"sample"}],"invariants":["stable"],"test_cases":["empty"],"risks":["risk"]%s}}}\n' "$id" "$MOCK_MODE" "$patch" | "$MOCK_MCP" | grep -qv isError
                        fi ;;
                    mismatch)
                        printf '{"task_id":"mismatch","verdict":"PASS","summary":"done","blocks":[],"notes":[]}' > "results/$id.json" ;;
                esac ;;
            *) exit 38;;
        esac
        echo '{"ok":true}' ;;
esac
