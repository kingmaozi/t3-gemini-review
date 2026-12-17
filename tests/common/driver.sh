#!/bin/sh
set -eu
[ "$1" = call ]
[ -d "$T3_GEMINI_REVIEW_HOME" ] || mkdir -p "$T3_GEMINI_REVIEW_HOME"
cd "$T3_GEMINI_REVIEW_HOME"
tool=$2
arg=$3
case "$arg" in *'"session":"t3-gemini-review-'*) ;; *) exit 31;; esac
id=${arg#*'"session":"t3-gemini-review-'}
id=${id%%'"'*}
case "$id" in ''|*[!a-zA-Z0-9_-]*) exit 31;; esac
assert_dispatch_owner() {
    owner=''
    IFS= read -r owner < dispatch.lock || [ -n "$owner" ]
    case "$owner" in *'"taskId":"'"$id"'"'*) ;; *) exit 44;; esac
}
case "$tool" in
    click|type_text|invoke_menu) case "$arg" in *'"delivery_mode":"background"'*) ;; *) exit 32;; esac ;;
    list_windows|get_window_state|set_value) case "$arg" in *delivery_mode*) exit 33;; esac ;;
    *) exit 34;;
esac
printf '%s %s %s\n' "$id" "$tool" "$arg" >> calls
case "$tool" in
    list_windows)
        if [ "$MOCK_MODE" = unavailable ]; then echo '{"windows":[]}'; exit; fi
        if [ "$id" != status ]; then
            assert_dispatch_owner
            echo "start $id" >> sequence
        fi
        echo '{"structuredContent":{"windows":[{"layer":0,"title":"常规","pid":1,"window_id":1,"width":5000,"height":5000},{"layer":0,"title":"Gemini - Settings","pid":1,"window_id":2,"width":5000,"height":5000},{"layer":2,"title":"Gemini","pid":3,"window_id":3},{"layer":0,"title":"other","pid":42,"window_id":4,"width":5000,"height":5000},{"layer":0,"title":"","pid":42,"window_id":5,"bounds":{"w":40,"h":10}},{"layer":0,"title":"Gemini","pid":42,"window_id":8,"frame":{"width":900,"height":800}}]}}'
        ;;
    get_window_state)
        case "$arg" in *'"window_id":8'*) ;; *) exit 35;; esac
        extra=''
        degraded_reason=null
        case "$arg" in
            *send_button*stop_button*)
                assert_dispatch_owner
                row='[4] AXTextArea'
                case "$MOCK_MODE" in
                    stalled) exec sleep 1 ;;
                    stuck|retry|slowretry)
                        if [ "$MOCK_MODE" = slowretry ]; then sleep 1.13; fi
                        if [ ! -f "resent-$id" ]; then
                            row="[4] AXTextArea value=$id\n[6] AXButton id=send_button"
                        fi ;;
                    delayed)
                        if [ ! -f "confirm-$id" ]; then
                            : > "confirm-$id"
                            row=''
                        elif [ ! -f "partial-$id" ]; then
                            : > "partial-$id"
                            extra=',"truncated":true'
                        else
                            row='[9] AXButton id=stop_button'
                        fi ;;
                esac ;;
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
                if [ -f "curmodel-$id" ]; then
                    IFS= read -r model < "curmodel-$id" || true
                elif [ "$MOCK_MODE" = carboninit ]; then
                    model=Carbon
                else
                    model=Neon
                fi
                if [ "$MOCK_MODE" = other ]; then model=NeonX; fi
                mode=切换到任务
                if [ -f "switched-$id" ] && [ "$MOCK_MODE" != mode ]; then mode=切换到对话; fi
                row="[2] AXButton id=chat-input-mode-assign $mode\n[3] AXButton id=tab_stop_model_selector (${model}，选择模型)\n[4] AXTextArea"
                if [ -f "menuopen-$id" ]; then
                    case "$MOCK_MODE" in
                        other) ;;
                        carbonfail) row="$row\n[11] AXButton (更深入的分析、4 Neon)" ;;
                        carbonshadow) row="$row\n[8] AXButton (Carbon 项目讨论) [id=sidebar.conversation.c_1]\n[10] AXButton (代码和复杂工作、4 Carbon)\n[11] AXButton (更深入的分析、4 Neon)" ;;
                        carbonambiguous) row="$row\n[10] AXButton (代码和复杂工作、4 Carbon)\n[12] AXButton (代码和复杂工作、4 Carbon)\n[11] AXButton (更深入的分析、4 Neon)" ;;
                        *) row="$row\n[10] AXButton (代码和复杂工作、4 Carbon)\n[11] AXButton (更深入的分析、4 Neon)" ;;
                    esac
                    case "$MOCK_MODE" in
                        carbontruncated) extra=',"truncated":true' ;;
                        carbondegraded) degraded_reason='"partial AX tree"' ;;
                    esac
                fi
                if [ "$MOCK_MODE" = delayed ]; then
                    if [ ! -f "new-$id" ]; then : > "new-$id"; row=''
                    elif [ -f "switched-$id" ] && [ ! -f "anim-$id" ]; then
                        : > "anim-$id"; row='[2] AXButton id=chat-input-mode-assign 切换到任务'
                    elif [ -f "anim-$id" ] && [ ! -f "model-$id" ]; then
                        : > "model-$id"; row='[2] AXButton id=chat-input-mode-assign 切换到对话'
                    fi
                fi
                if [ -f "clear-$id" ]; then
                    extra=',"elements":[{"element_index":4,"value":"","element_token":"s00000002:4"}]'
                else
                    case "$MOCK_MODE" in
                        draft|uncleared) extra=',"elements":[{"element_index":4,"value":"previous task"}]' ;;
                        draftbutton) row="$row\n[5] AXButton id=send_button" ;;
                        drafttext) row="$row value=previous" ;;
                        draftprompt) row="$row (@t3-gemini-review previous)" ;;
                    esac
                fi ;;
            *)
                row='[5] AXButton id=send_button'
                case "$MOCK_MODE" in stuck|stalled) row="$row\n[4] AXTextArea value=$id" ;; esac
                if [ "$MOCK_MODE" = nosend ] || { [ "$MOCK_MODE" = delayed ] && [ ! -f "ready-$id" ]; }; then
                    : > "ready-$id"; row="[4] AXTextArea value=$id"
                fi ;;
        esac
        printf '{"result":{"snapshot_id":"s00000001","elements_complete":false,"degraded_reason":%s,"tree_markdown":"%s"%s}}\n' "$degraded_reason" "$row" "$extra" ;;
    invoke_menu)
        case "$arg" in *'"path":["文件","发起新对话"]'*) ;; *) exit 36;; esac
        echo '{}' ;;
    set_value)
        assert_dispatch_owner
        case "$arg" in *':4"'*'"value":""'*) ;; *) exit 41;; esac
        if [ "$MOCK_MODE" = uncleared ]; then echo '{"effect":"refused"}'; exit; fi
        : > "clear-$id"; echo '{}' ;;
    type_text)
        case "$MOCK_MODE" in
            draft*) case "$arg" in *'s00000002:4'*) ;; *) exit 42;; esac ;;
        esac
        case "$arg" in *@t3-gemini-review*review_get_brief*review_list_files*review_search_code*review_read_file*review_submit_result*|*@t3-gemini-review*review_get_brief*review_list_files*review_search_code*review_read_file*advise_submit_result*allowedPaths*) ;; *) exit 37;; esac
        [ "$MOCK_MODE" != refused ] || { echo '{"effect":"refused"}'; exit; }
        echo '{}' ;;
    click)
        case "$arg" in
            *:1\"*) ;;
            *:2\"*) [ ! -f "switched-$id" ] || exit 43; : > "switched-$id" ;;
            *:3\"*) : > "menuopen-$id" ;;
            *:10\"*|*:12\"*) printf '%s\n' Carbon > "curmodel-$id"; rm -f "menuopen-$id" ;;
            *:11\"*) printf '%s\n' Neon > "curmodel-$id"; rm -f "menuopen-$id" ;;
            *:5\"*|*:6\"*)
                assert_dispatch_owner
                echo "end $id" >> sequence
                case "$MOCK_MODE" in
                    retry|stuck|slowretry)
                        case "$arg" in
                            *:5\"*) echo '{}'; exit ;;
                            *:6\"*) [ "$MOCK_MODE" = stuck ] || : > "resent-$id" ;;
                        esac ;;
                esac
                case "$MOCK_MODE" in
                    pass|menu|draft*|retry|slowretry|delayed|carbon|carboninit|carbonshadow)
                        printf '{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"review_submit_result","arguments":{"task_id":"%s","verdict":"PASS","summary":"done","blocks":[],"notes":[],"unchecked_scope":["manual"]}}}\n' "$id" | "$MOCK_MCP" | grep -qv isError ;;
                    auditblock|carbonaudit)
                        printf '{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"review_submit_result","arguments":{"task_id":"%s","verdict":"BLOCK","summary":"found bug","blocks":[{"file":"src/lib.rs","line":3,"title":"race","trigger":"concurrent","expected":"serial","actual":"race","impact":"corrupt","evidence_type":"static_trace"}],"notes":[{"title":"suspect","detail":"maybe","upgrade_condition":"repro"}],"unchecked_scope":["manual"]}}}\n' "$id" | "$MOCK_MCP" | grep -qv isError ;;
                    plan|patch|forged)
                        grep -q "$id type_text .*advise_submit_result" calls
                        patch=''
                        if [ "$MOCK_MODE" = patch ]; then
                            grep -q "$id type_text .*advise_stage_edits" calls
                            printf '{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"advise_stage_edits","arguments":{"task_id":"%s","edits":[{"op":"replace","path":"src/lib.rs","old_text":"old","new_text":"new"}]}}}\n' "$id" | "$MOCK_MCP" | grep -qv isError
                        elif [ "$MOCK_MODE" = forged ]; then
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
