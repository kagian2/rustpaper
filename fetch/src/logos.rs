//! Pictures of letters. None has a tab, and all end where their last letter is.

pub const ALL: [(&str, &str); 7] = [
    ("windows", ""),
    ("ten", ""),
    ("seven", r"
        ,.=:!!t3Z3z.,
       :tt:::tt333EE3
       Et:::ztt33EEEL @Ee.,      ..,
      ;tt:::tt333EE7 ;EEEEEEttttt33#
     :Et:::zt333EEQ. $EEEEEttttt33QL
     it::::tt333EEF @EEEEEEttttt33F
    ;3=*^```'*4EEV :EEEEEEttttt33@.
    ,.=::::!t=., ` @EEEEEEtttz33QF
   ;::::::::zt33)   '4EEEtttji3P*
  :t::::::::tt33.:Z3z..  `` ,..g.
  i::::::::zt33F AEEEtttt::::ztF
 ;:::::::::t33V ;EEEttttt::::t3
 E::::::::zt33L @EEEtttt::::z3F
{3=*^```'*4E3) ;EEEtttt:::::tZ`
             ` :EEEEtttt::::z7
                 'VEzjt:;;z>*`"),
    ("paper", r"
   __________________________
  /                         /|
 /  .-~~-.        *        / |
/__/______\_______________/  |
|  \      /    .          |  |
|   `-..-'          /\    |  |
|        /\        /  \   |  |
|  /\   /  \  /\  /    \  |  |
| /  \_/    \/  \/      \_|  /
|/                        | /
|_________________________|/"),
    ("sword", r"
                          .=
                        .=@#
                      .=@@#'
                    .=@@#'
                  .=@@#'
                .=@@#'
       \\     .=@@#'
        \\  .=@@#'
         \\=@@#'
          \\#'
         // \\
        //   \\
      .//     \\
     (_)       `"),
    ("kitten", r"
      /\_____/\
     /  o   o  \
    ( ==  ^  == )
     )         (
    (           )
   ( (  )   (  ) )
  (__(__)___(__)__)"),
    ("none", ""),
];

/// Its lines, each as they are.
pub fn find(name: &str) -> Option<Vec<&'static str>> {
    let (name, text) = ALL.iter().find(|l| l.0.eq_ignore_ascii_case(name))?;
    const FULL: &str = "\u{2588}\u{2588}\u{2588}\u{2588}\u{2588}\u{2588}\u{2588}\u{2588}\u{2588}\u{2588}\u{2588}\u{2588}\u{2588}\u{2588}  \u{2588}\u{2588}\u{2588}\u{2588}\u{2588}\u{2588}\u{2588}\u{2588}\u{2588}\u{2588}\u{2588}\u{2588}\u{2588}\u{2588}";
    Some(match *name {
        "windows" => [[FULL; 7].as_slice(), &[""], &[FULL; 7]].concat(),
        "ten" => vec![
            "                    ....iilll",
            "          ....iilllllllllllll",
            "....iillll  lllllllllllllllll",
            "llllllllll  lllllllllllllllll",
            "llllllllll  lllllllllllllllll",
            "llllllllll  lllllllllllllllll",
            "llllllllll  lllllllllllllllll",
            "",
            "llllllllll  lllllllllllllllll",
            "llllllllll  lllllllllllllllll",
            "llllllllll  lllllllllllllllll",
            "llllllllll  lllllllllllllllll",
            "`^^^^^^lll  lllllllllllllllll",
            "          ````^^^^^^lllllllll",
            "                    ````^^^^l",
        ],
        _ => text.trim_start_matches('\n').lines().collect(),
    })
}
