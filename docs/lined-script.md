# Lined Script

A lined script shows which takes cover each line of dialogue or action. Use it to find an actor’s reading, compare it with another take, or see where a character is offscreen.

Open **Window → Lined Script**. The built-in **Help** tab is a practice script with FilmCraft’s sample footage. The opening exchange has two takes to compare. Each step has its own setup. Desert Dunes shows partial coverage. Its first candle covers USER’s question, and the second includes HELP’s reply. Misty Forest continues to the last line, with marks for both speakers in the final exchange. Neon Loop shows three resets from one source, each cued to a different point in the clip. Double-click a mark beside the opening dialogue, then press **Space** in Source to play. Try the same line on the other candle to compare takes. You can edit Help and add marks while you practice. Those edits reset when you leave the tab or reopen the project.

## Open and organize scripts

- Choose **Import** to open a UTF-8 plain-text screenplay. Each hard line break becomes a script row. Five empty rows above the text leave room for setup thumbnails. Long rows wrap when the panel narrows and keep their marks.
- Choose **Blank** to type or paste a script. Edit mode turns on and the caret starts on row 5, below four empty rows. With Edit on, press **F2** on a focused row to edit its text.
- Double-click a script in **Project** to open its tab. Drag tabs to reorder them. With a tab focused, use Left or Right to switch tabs and Shift+Left or Shift+Right to move the tab. Escape cancels a drag. FilmCraft remembers the tabs, their order and the active script when you save the project.
- Click the **×** beside the active tab’s name to close it. You can reopen the script from Project. Help returns when the last script closes, or you can choose **? → Show Help script** at any time.

## Add takes and read their numbers

Click the first row a take covers, then Shift-click the last. Drag a clip or group from **Project** onto those rows. A thumbnail identifies the setup. Beneath it, a numbered box identifies the take, and a vertical line called a *candle* spans its coverage. To add another take to the same setup, select its rows and drop the clip directly on the shared thumbnail. To start another setup, drop beside the thumbnail.

For setup 07B, enter 1, 2, and 3 in the **Take** column for the three clips so each candle’s box shows its take number. To fill in Take, select the source clip in **Project**, open **Window → Metadata**, and enter the number in **Clip → Take**. To see the column in Project **List** view, right-click a column heading, choose **Metadata Display…**, and enable **Take**.

Each candle reads Take from its linked Project item, including audio clips, subclips and multicamera groups. If two candles use the same clip or group, both show its logged take number. Each box displays the first two characters. Hover over it to read the full value. When Take is blank, the box shows the candle’s position in the setup.

Click a take number or candle to show that take in the shared thumbnail. With the take selected, press Left or Right to change the thumbnail frame. Hold the key to shuttle faster. Each take remembers its own frame. Double-click the thumbnail to cue that frame in Source.

Hold Cmd on macOS or Ctrl on Windows/Linux and drag a thumbnail to move its setup and candles together. Use the same modifier to drag a take number horizontally and reorder candles within the setup. You can also right-click the number and choose **Move Left** or **Move Right**.

## Mark a line and compare readings

1. Double-click the candle at the row you want to mark to open that take in **Source**. Find the frame where the line begins.
2. Click **Add script mark** (the split-circle button). Two half-circles appear beside the candle on that row.
3. Mark the same line on another take. Double-click either mark and press **Space** to hear that reading. A single click cues Source and keeps keyboard focus in Lined Script.

To mark as you watch, select a candle and use the joined **Play | Record** control. **Play** auditions the take in Source. **Record** plays it and lets you click the candle beside each line as you hear it. Each click saves the current Source frame. Clicking a marked row again updates its timing. You can switch between Play and Record mid-take. Click the active half again or press **Space** in Lined Script to stop. To see the picture while marking, dock Source beside Lined Script.

By default, Source cues **half a second before** the marked frame. Open the wrench, **Lined Script Display Settings**, and adjust **Pre-Roll Playback** from 0 to 5 seconds in 0.1-second steps. Choose 0 to cue the marked frame exactly. The lead-in stops at the linked source’s start. Double-clicking between marks cues an estimated position with the same lead-in. A candle without marks cues the start of the source.

Select candle rows and click **Mark offscreen** to toggle the zigzag for that passage. Click the **Color candle** swatch to color the selected rows. Right-click the swatch, or focus it and press Shift+F10, to pick a color. To use the current swatch by keyboard, assign **Apply Candle Color** in **Edit → Keyboard Shortcuts**.

To identify a whole setup by color, right-click its shared thumbnail and choose **Tree Outline Color**. This colors the thumbnail border, take-number boxes, connectors, candle outlines and end caps. Each candle keeps its fill and individual row colors. Choose **Theme Default** to restore the theme outline.

## Navigate and adjust the display

Use **Sc:** and **Pg:** to jump to a labeled row. To assign or edit a label, select the row and click the **+** next to the corresponding dropdown. Scene labels can include letters, such as `BB29`. **Search script** finds text across the active script. Use the attached arrows or press Enter and Shift+Enter to step through matches.

Open the **Lined Script Display Settings** wrench to change how the script reads.

| Control | Effect |
| --- | --- |
| Text size and Row spacing | Change the type size or adjust the extra space per row from 0 to 12 pt. Reduce row spacing to fit more lines at the same type size. |
| Left margin and Wrap margin | Set where text begins and wraps. You can also drag the two markers on the ruler. |
| Thumbnail size | Scale the setup picture while preserving its proportions. |
| Candle width | Adjust the candle stroke and the size of its half-circle marks. Wider marks automatically move neighboring take columns apart. |
| Candle distance | Set the gap between the outer edges of marks on adjacent takes in one setup. The default is **3 pt**, adjustable from **2 to 10 pt**. |
| Keep setup thumbnails visible while scrolling | Keep the thumbnail and take numbers in view as you scroll through a long candle. |
| Show row colors and Show line numbers | Toggle alternating row shading and the row numbers in the left gutter. |
| Show page controls and Hide page numbers in the right margin | Show the **Pg:** toolbar control or hide printed page labels independently. The toolbar control starts hidden. |

## Edit, copy and recover

Turn on **Edit** (the pencil) to change screenplay text or headings. Click a row to type. Pasting inside a row edits its text. Pasting on the canvas inserts new rows after the selection, or appends them when nothing is selected. Scene and page labels, takes, marks and candle colors can also be changed with Edit off.

To copy a passage with its takes, hold Option on macOS or Alt on Windows/Linux and drag across the rows and trees. Copy, switch to the destination tab, select the insertion row, turn on **Edit** and paste. The copied passage includes the intersecting coverage, marks, offscreen passages and row colors.

Shortening a candle hides annotations outside its coverage. Extend it again to reveal them. Deleting a script row removes its annotations. To remove a mark, candle or entire setup, select it and press Delete or Backspace. Select the thumbnail to delete the whole setup. **Edit → Undo** restores a deletion.

To delete a whole script, select it in **Project** and press Delete or choose **Clear** from its context menu. Use **Edit → Undo** to recover it while the deletion is in the project history. The built-in Help tab can be closed and reopened from **?**.

If a candle’s source goes offline or is deleted, drop the replacement clip on its candle or thumbnail, or choose **Rebind to Selected Project Clip**. FilmCraft uses source identity or a footage fingerprint to reconnect matching candles across scripts. Review the replacement if it changes the footage or excludes existing marks.
