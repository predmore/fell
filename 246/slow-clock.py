"""Apply a disposable 1/10-speed clock to a capture build."""

from pathlib import Path
import sys

file = Path(sys.argv[1])
source = file.read_text()
original = """        real.checked_sub(self.lag).unwrap_or(real)
    }

    /// Motion time now"""
slowed = """        static EPOCH: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
        let moment = real.checked_sub(self.lag).unwrap_or(real);
        let epoch = *EPOCH.get_or_init(|| moment);
        if moment >= epoch {
            epoch + (moment - epoch) / 10
        } else {
            epoch - (epoch - moment) / 10
        }
    }

    /// Motion time now"""
assert source.count(original) == 1, f"could not find Clock::at in {file}"
file.write_text(source.replace(original, slowed))
