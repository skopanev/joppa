-- Leave free space in each page of objects, so more status updates can stay on the same page.
ALTER TABLE joppa.objects SET (fillfactor = 80);
