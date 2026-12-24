/* SPDX-License-Identifier: GPL-3.0-or-later */
#include <config-util.h>
#include <config.h>
#include <assert.h>
#include <sys/stat.h>
#include <unistd.h>

#include "grub-core/kern/emu/query.c"
#include "grub-core/kern/emu/hostfs.c"
#include "grub-core/kern/err.c"

int
main (int argc, char **argv)
{
  const char bytes[] = "snapshot";
  char buffer[sizeof (bytes)];
  struct grub_file file = { 0 };
  FILE *source;
  grub_ssize_t count;
  grub_size_t i;

  assert (argc == 3);
  source = fopen (argv[1], "wb");
  assert (source);
  assert (fwrite (bytes, 1, sizeof (bytes), source) == sizeof (bytes));
  assert (fclose (source) == 0);
  grub_emu_query_start (argv[2], 0);
  file.name = argv[1];
  assert (grub_hostfs_open (&file, file.name) == GRUB_ERR_NONE);
  assert (file.query_identity.valid);
  grub_emu_query_track_environment (&file, bytes, sizeof (bytes));

  memset (buffer, 0, sizeof (buffer));
  count = grub_hostfs_read (&file, buffer, sizeof (buffer));
  assert (count == sizeof (bytes));
  assert (memcmp (buffer, bytes, sizeof (bytes)) == 0);
  file.offset = sizeof (bytes);
  assert (grub_hostfs_read (&file, buffer, 0) == 0);
  assert (grub_errno == GRUB_ERR_NONE);

  for (i = 0; i < 3; i++)
    {
      grub_size_t length = i == 0 ? 1 : i == 1 ? 0 : (grub_size_t) -1;
      file.offset = sizeof (bytes) + (i == 1);
      memset (buffer, 0x5a, sizeof (buffer));
      grub_errno = GRUB_ERR_NONE;
      count = grub_hostfs_read (&file, buffer, length);
      assert (count == -1);
      assert (grub_errno == GRUB_ERR_OUT_OF_RANGE);
      assert (strcmp (grub_errmsg, "query environment read exceeds its block") == 0);
      for (grub_size_t j = 0; j < sizeof (buffer); j++)
        assert (buffer[j] == 0x5a);
    }
  grub_errno = GRUB_ERR_NONE;
  assert (grub_hostfs_close (&file) == GRUB_ERR_NONE);
  assert (unlink (argv[1]) == 0);
  return 0;
}
