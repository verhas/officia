// What the script editor uses of CodeMirror 6, bundled into one file:
// web/common/codemirror.js. Rebuild with `just codemirror`.
export {EditorView, keymap, lineNumbers, highlightActiveLine, highlightActiveLineGutter,
  drawSelection, highlightSpecialChars, rectangularSelection, crosshairCursor, dropCursor,
  hoverTooltip} from '@codemirror/view';
export {EditorState, Compartment} from '@codemirror/state';
export {defaultKeymap, history, historyKeymap, indentWithTab, toggleComment} from '@codemirror/commands';
export {indentUnit, indentOnInput, bracketMatching, foldGutter, foldKeymap,
  syntaxHighlighting, HighlightStyle, syntaxTree} from '@codemirror/language';
export {searchKeymap, highlightSelectionMatches} from '@codemirror/search';
export {autocompletion, completionKeymap, closeBrackets, closeBracketsKeymap,
  snippetCompletion} from '@codemirror/autocomplete';
export {linter, lintGutter, lintKeymap, setDiagnostics, forceLinting} from '@codemirror/lint';
export {python} from '@codemirror/lang-python';
export {tags} from '@lezer/highlight';
