"""Every icon derived from the masters in assets/icon/ exists, the large versions agree with
one another, and the smallest sizes come from the tiny master."""
import sys
import unittest
from pathlib import Path

from PIL import Image, ImageChops

sys.path.insert(0, str(Path(__file__).resolve().parent))
import icons  # noqa: E402


def at256(source):
    img = source if isinstance(source, Image.Image) else Image.open(source)
    return img.convert("RGBA").resize((256, 256), Image.LANCZOS)


class IconsTest(unittest.TestCase):
    def test_all_exist(self):
        masters = [icons.MASTER, icons.SMALL_MASTER, icons.TINY_MASTER]
        for path in [*icons.PNGS, *icons.TINY_PNGS, icons.ICNS, icons.ICO, *masters]:
            self.assertTrue(path.is_file(), path)

    def test_same_picture(self):
        ref = at256(icons.UI / "gogosql-256.png")
        others = [icons.ROOT / "installer/linux/icons/256.png",
                  icons.ROOT / "assets/icon/gogosql-1024.png", icons.ICO]
        for path in others:
            self.assert_same(ref, at256(path), path)

    def test_macos_icon_has_its_margin(self):
        large = Image.open(icons.ROOT / "assets/icon/gogosql-1024.png").convert("RGBA")
        self.assert_same(at256(icons.macos(large, icons.TILE, 1024)), at256(icons.ICNS), icons.ICNS)

    def assert_same(self, a, b, path):
        diff = ImageChops.difference(a, b)
        worst = max(hi for _, hi in diff.getextrema())
        mean = sum(diff.convert("L").getdata()) / 256**2
        self.assertLess(mean, 3, path)
        self.assertLess(worst, 80, path)

    def test_tiny_sizes_from_tiny_master(self):
        """Each tiny file looks more like the 16 px Linux icon than like the large master."""
        small = at256(icons.ROOT / "installer/linux/icons/16.png")
        large = at256(icons.UI / "gogosql-256.png")
        ico = Image.open(icons.ICO)
        ico.size = (16, 16)
        files = [p for p, size in icons.PNGS.items() if size <= icons.TINY_MAX]
        for name, img in [("ico 16", ico), *((p.name, Image.open(p)) for p in [*files, *icons.TINY_PNGS])]:
            img = at256(img.convert("RGBA").resize((16, 16), Image.LANCZOS))
            large16 = at256(large.resize((16, 16), Image.LANCZOS))
            self.assertLess(mean_diff(img, small), mean_diff(img, large16), name)


def mean_diff(a, b):
    return sum(ImageChops.difference(a, b).convert("L").getdata()) / 256**2


if __name__ == "__main__":
    unittest.main()
