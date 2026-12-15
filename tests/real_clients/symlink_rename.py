"""Rename symbolic links with ftplib: the link moves, its target stays, and
neither name may lead outside the root.

The harness creates `link_to_file` (to `hello.txt`), the dangling link
`dangling` and `up` (to the root's parent), then checks the links on disk.
"""
import ftplib
import sys

with ftplib.FTP() as ftp:
    ftp.connect('127.0.0.1', int(sys.argv[1]), timeout=10)
    ftp.login()
    assert ftp.rename('link_to_file', 'renamed_file').startswith('250 ')
    # Renaming the entry must not need its target.
    assert ftp.rename('dangling', 'renamed_dangling').startswith('250 ')
    names = set(ftp.nlst())
    assert {'renamed_file', 'renamed_dangling'} <= names, names
    assert not {'link_to_file', 'dangling'} & names, names
    assert ftp.size('renamed_file') == 11
    for source, destination in (('renamed_file', 'up/moved'), ('up/hello.txt', 'stolen')):
        try:
            ftp.rename(source, destination)
        except ftplib.error_perm as error:
            assert str(error).startswith('550 '), error
        else:
            raise AssertionError(f'renamed {source} to {destination}')
    assert ftp.sendcmd('NOOP').startswith('200 ')
