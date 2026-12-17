FLICK FOR LINUX - TEST BUILD
============================

Flick is a right-button gesture menu:
  - quick right-click        -> normal right-click, nothing changes
  - hold right + flick       -> fires a shortcut (see the ring below)
  - hold right still ~0.25s  -> a ring menu appears around the cursor

      Undo   Select All   Redo
      Prev      (ring)    Next
      Cut      Paste      Copy

This is the first Linux build and it has never run on a real Linux machine yet.
It logs everything it does, so a single test run tells us what to fix.


SETUP (once)
------------
  1. Unpack and go into the folder:
       tar xzf flick-linux-x86_64.tar.gz
       cd flick-linux
  2. Run the setup script. It asks for your password once:
       ./setup.sh
     Every line should say OK.


IF THE MOUSE MISBEHAVES
-----------------------
Your keyboard always keeps working. Press Ctrl+C in the terminal Flick runs in
(or run: pkill flick). The mouse goes back to normal instantly; the kernel
releases it the moment Flick stops.


THE TEST (about 5 minutes)
--------------------------
Start it in a terminal and leave that terminal open:
    ./flick

Then try these, and note anything that seems off:

  1. Quick right-click on the desktop, in a file manager and in a browser.
     The normal context menu should appear, same as always.
  2. In a text editor, type a few words, then hold right and flick UP
     (Select All), then flick DOWN-RIGHT (Copy), click at the end of the text,
     and flick DOWN (Paste). The text should be duplicated.
  3. Flick UP-LEFT (Undo) and UP-RIGHT (Redo).
  4. In a browser, open a couple of pages, then flick LEFT (back) and
     RIGHT (forward).
  5. Hold right without moving for half a second. The ring should appear
     centered on the cursor. Move around: a bubble follows the direction.
     Release in the middle: nothing should happen.
  6. Check everything else still feels normal: left click, double click,
     drag, scroll wheel, middle click, side buttons, pointer speed.
  7. If the mouse is wireless, switch it off and on again, then repeat step 2.
  8. Press Ctrl+C in the terminal to quit. The mouse should be normal.

Then send back:
  - the file  ~/flick-log.txt
  - one line per thing that felt wrong, with the step number

To remove the setup later:  ./setup.sh --uninstall
