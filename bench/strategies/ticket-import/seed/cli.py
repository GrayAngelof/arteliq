import json
import sys

from tickets import create


def main(args):
    if len(args) == 3 and args[0] == "create":
        print(json.dumps(create(args[1], args[2]), ensure_ascii=False))
        return 0
    print("usage: create ID TITLE", file=sys.stderr)
    return 2


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
