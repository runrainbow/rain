// Levenshtein distance: see levenshtein.rn. levenshtein_distance and
// calculate_distances follow github.com/bddicken/languages, levenshtein/rust
// (src/levenshtein.rs, src/bin/run.rs) with its CostInteger set to u32 as
// run.rs sets it: the asserts, the shorter word along the rows, two fresh
// rows per pair swapped after each character, every index checked, the
// results in a Vec summed in u32 after calculate_distances returns.
use std::convert::TryFrom;

const PASSES: usize = 10;

const WORDS: [&str; 72] = [
    "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
    "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
    "cccccccccccccccccccccccccccccccccccccccccccccccccccc",
    "ddddddddddddddd",
    "eeeeeeeeeeeeeeeee",
    "ffffffffffffff",
    "ggggggggggg",
    "hhhhhhhhhhhhhhhhhhhhhhhhhhhhh",
    "iiiiiiiiiiiiiiiiiiiiiiiiiiiii",
    "jjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjj",
    "kkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkk",
    "llllllllllllllllllllllllllllllllllllllllllllll",
    "mmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmm",
    "nnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnn",
    "ooooooooooooooooooooooooooooooooo",
    "pppppppppppppppppppppppppppppppppppppppppp",
    "qqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqq",
    "rrrrrrrrrrrrrrrrrrrrrrrrrrrrr",
    "ssssssssssssssssssssssssssssss",
    "tttttttttttttttttttttttttt",
    "uuuuuuuuuuuuuuuuuuuuuuuuu",
    "vvvvvvvvvvvvvvvvvvvvvvvvvvvvv",
    "wwwwwwwwwwwwwwwwwwwwwwwwwwwwwwwwwwwww",
    "xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx",
    "yyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyy",
    "zzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzz",
    "QWERTYUIOPASDFGHJKLZXCVBNMqwertyuiopasdfghjklzxcvbnm",
    "1234567890",
    "QWERTYUIOPASDFGHJKLZXCVBNMqwertyuiopasdfghjklzxcvbnm1234567890",
    "mnxbckfjquwhduywetdftfqrcfgzbxmcsdlsppweuouhftvjcsmnbsdvuqtfvcjbxmcnbkaoqwerpweiurigjhdfjbmsbjgqiuyeiruyoisbnsvuyfguweygrhoaiosjdkjhfbsjhdvfkqjnoi",
    "gaywgeudgaewytfvajsdvfjahsdvfjhsdfjhgsfjhqowiueryiuweytruiyytfyqvhgvzxncbsidfjdflsdfpwoeiriuwheuyfvydtvqyuygbhskdjfbkajbuywgduywegfvsnmwehriygwuerygwerdfjhsdfsdkfhbsjdhfjuavufywefhuwlihfoqwehqrwheiruyuyqgruwieqrhsdjhfbjwhvdfisdufhikquhweifgbwfisdhfksjdhfiwuh",
    "ASDFHWERFIWSHHSDFJWERPWFOAHDSDFXMCVNWMERKJQEOQIWRUQIHJSBFSDFKJSDFOWIERIOU",
    "werkjhiauwryisydgcfkjsdfkjsjdhfguiyqgtfsdfSDGFDSFGwsrhqwigdeyiwefDFBdkqedfgdFHGHKJiFHTYRGFsefjhwhsgdfjhhjsdfDWEfsdfWEFfbgFGjYuioIOpvbnVBNSDFadfsSDFwegsdgfAWFDFGDFghjTyIGHJREGFsddqwdsdfweaWQAZZSDGgnlpHmHJMgkOYUTDFGSFSDFSDFDHGDFGSDFDGRFjhbjshdgfjhgsdfSDGDFG",
    "kjsdfkhgwieyfguwsyefgsdfSDFGJSDAKFDSAFIRFYUDSFHSBVXCVBNMSDKFJWOYSDFHKADSDnfsdfjbjshdbfkwjbfksdbfhwbkyguygyfshbcdmnxbvcmnsdkfsdfsdflspflwoekorwueiruygwuygjshbvnbvzcjsuhfdiuhsdfghkwjhdfiwegfjdhsgfbksjhfksdhgfhsdhfghfgfgfsjdjfhkwjehoueuq",
    "abcdefghijklmnopqrstuvwxyz",
    "thistringisnottoolong",
    "howcanwemakeabetterstringforcomparing",
    "absfeiihdkkeiurmnslkspoiqwrjlnjna",
    "jsfjlqpowiuewriugbsdmfasgdfqsfwwiewurmxbcaslkdjp",
    "qwerdsdftffygfuhbuhiok",
    "sfhdgafsdhafsdjaweqwueytuqwyefgagsdgfasdfajfgsieufowerpoafposdfmnxbcvjlkhhgdfkjasfguysdfuayfgjhvf",
    "ygiuwoqupqowei",
    "sjxvkzjha",
    "hfgauyiuyrwer",
    "sdf",
    "dsfgsdfdfg",
    "dfgdswefdsdgd",
    "ffhfghsdfghsdfeuryiwuyeriudhfmnsbmnbvsgdfkuweifgwefgisdgf",
    "sdfskdfhgksugfweriuwersdkfjbsewoir",
    "sfdqrieyft",
    "sdfnueyrtuwyerowierpoipmvmcxnvmnbsdnfbajeygruywgefugsdbaqwriuweuywiuyer",
    "dsfjgfuywegfugsufgqfgdjsdhfjhsdgfhsgdfiweoruoweruwer",
    "sdfhyairuywoerfuetuopiufudsvxcbvmsdflksfwpeoriiueief",
    "dsfygweurytwueyr",
    "sdfshfgwegfisfisdgfowuyeridfs",
    "sdfhsdfgsudyfguwyef",
    "sdfjsgdfysgdfuwgueyfs",
    "dfsgdfusgdfiweoriuwqoiru",
    "ygdifuwuoerupweurpquerowehmnxcbvmnxbvjcquqyerypeiproweur",
    "fhsdgfygsdfuygsudfgufrpesifgsdfshdfbuwyveugfud",
    "fefgiuyegsiufygdfigreoquyarcfdbnmnsbfdlsdfoiweprisdfqbyefg",
    "sdfugwuefgusdygfuygwdufytwuqytueryt",
    "efsgdvfuysgfdusydfuywguyeryoqurwreiueieieiiii",
    "ciladucljdamhnafrxyabwuihrusmthypjxormffegjwxioyztsdwqemzjdfpsbstscxpqfgliqtoezehopjtzbekjvfghqxotwmpzoclmnwrmneiychsxxmgbaqnkywzuedcxsdrlqikzqlsrtlfmpkfqufpsbtpokecnyzfszcwlmwvxlsfasnnczokjvwkiveolmazdfpeqolyrxwmtypjehhmcvqdqemtyejtmsklrzfjtrrgikmxysresklrfrnajbrvnervinidqyzyhskidcbznfbqceuqzjtqblchbiksucagzdgfecifkuzicqudruyvqfvgpphdgbgpnqnezgnytnfzkukrixzhcrcqqsudhjepbubovjyzzuldkdhtdxdbosobyhwwoznxlkhvfehkcgbgayvfgnknpvjnkacsgrqibtstmdfhlsxtxxajxkfxuyazuhdcrtgcqwpxepyhbwvagvapjieblzcndfvccqfowcywzfjcvntcojgvnfdjlaildwdspavuuapzuogrhbbbxirslwoangzaazoxpifzonsxcxpyiyychflrngbptxpbkoylbyxmpbnflomqjseshsnkiagpeoozqaciokvoylidkxbmsggbwvwsiftpxonegkehedndqklwqlrniynpsxqelgojeumiqzwpsbkxqyxucilxknsemdsqyzrnxunkfzddixoqypczwqyptzsanhpmukuakvsnm",
    "pcphdqvsypkrtdrapqgtqjmvglkhmagqicdybzkypoqizspklamubzprzlvtmxchmffbbzyjcwouilyjbgyjntfoydqynskkasmgeyvgnftvuafygmkawjtnxobtqrfqlbfwxvcywriyqzbajprwppetwhittxosgbszjkyhzgikbvqxqjjzewamuytlhvcgieiplubnpytlyufgvcsnjqrrcoerfstuufhhnavguvidfhcgegwobhqlwoygkqsybdexebxulsjaaytvoqczcbmgttrdzmxwcghnhvctglxdlyijvntmllpsxqondgedvqoxjrnuojxpjkzpqbzdtqmodcvfgwlrfsrvbcrsbbczmdfrckwayketmbonwuiyycdcarisadqfzqnndgczebayusocliunyvafzbbajpituggnunjyavmbwrtdzuhtwruaaopqtexttswganmeygnllslydgxvvucaduzlwcvunxcviylczdxvamgqhizamqieamelxxwqdsxbhuxbonaxdqzwfhscfbbyiuyjrxljojbcpqulyyuwsaxlslndurxpqnwkmiurlxomabifjbvmcmhlsrwocplsiarlneumnuszbpcnzhwgnnacljcfeeqxhyzdpeqvtaeginolqasryjrqalzbmfixxluptzcvyjjethrmduvexirrbubtkjbvlpyfmmsbwrdxkwtmpxuvskynwukscubrqberfrohcv",
    "pbhtvthettcalymdulmwqdlaueoncapmivpqxrkwxftgfdieswqorpeioemdbyeottaaqykgusiytxyxcdasllsxsbghdxmltqlljyhwepujhfwwbrrnoldkffucjteyppxjekmnqisdpscvtjwsluqfmjiuccceajrfljnckacdcyjaxatmvwhmdcchbjcstcqojfndazizyiaibgmxjrsqdtrfqewexbdqydkewtkjnucangkozhjzzhbyswyaetrefvqmhehegkipihtnxrnslunhilgguldgohhjpywioiyvlaeijsgxhzdwtppyxqfunacgwdrfbacclfdnjjuclwgnczrohzbvokvddjggevecbxrdtjzzecowrybrgkglklgsxsqqpmvqjmpujwicwwtnzeqbtltrhmscviynphrrbjomupuftxkztahusxqttoqfsbmfccuutmtjbxfpxychlprtusjtprvloiwxbaxrclocroawtyqrqpkneacgwlcfhmojnyqckwuvyjtqnjulbxkauqlglbjgezpzepxxfprjnejzbrbhqvpcrnfqulqsygkgzrtltspneflnbgtoxjrsntxoonruzpiflkicnjxrzptlfhkdnxgyurpdcbnmtithjgefnctuifcevijjgxisoedsskmrlebkyspdlhomtkinvpmaxcwdfhruhsjicbngvuprexnjqsuipwkcxspyxebsjiufozlxsf",
    "tmnofufaswjqxgtgfikeynglcleewqeildlrxpvnbzzfhvxctvkezsizatjpyylxofxzqirqtbmolczugnwfzryubpplgxtnxmwhuplmsnhuvpaglnmjwgczwvqituuwoptnwuicspomvabjfwwxigvoylxikvnoxclvsvllzbstlwdzpflpesnmnphkxgbbefugkjiljmibzyhsrhzjqampwxbbmqyxflxiddtapreugpapjgdcamddpazkiqscmdaexqrxxikmvorknolxrazllhydynlykfmomatgsvnzutqqitlhcgbtecnfvkxyplbtqfpqxqsdmoeozuyziqqjusaiqptzyqivxevmyljlmkxolnwotfcdxgpwddzvkjrzdtakpdcjfbjutlxvubhymgtgworvhtcrqkydokmiicytcoyadoqvwrbdvaaytomblkgmrbvkorxuvuekhmcxtidikqmtqqjuvgdnfoggzfwbbhyiapwxvitmpzjfkkiacclhllcyfyfivgmakjvwiyilnamdjviqpzzljijmazdtpvfkzzqwcosrccefejvucrajvgsdfmtwsmafzsphpabwagogrmgmedfhythkrbgcmgwiifpepdauzvzsudytbglakwjdvmuhbtxmdlgzqngufgsexryvsognovsnbrdmbxgzgqehzqcvcfbqeznqdoldjikbrvwzyhubipxcbznkcvnlktlmqxtqpwdbbw",
    "sueqlxtargptilfhfwdcvfbewyqmgvuhefcmitjpqwknqmettwqmhgkszucrnwnxlnjeudtpepklpzkhcxstaghuzvykxqocjgsdusnpujtjfeshwhfmjroxouvvqdejyjsinwcmucgluyuzvqcrszwnbcqpnbuxvyvxldlrqecycyohpmulguywwrjcqerqiazhghmwinthjbuvoipgnhqdyuaiattijqzihdghzlehzcilhujhscpuppdotiqcydqwjisjvkhtvualxdrypdbjpldvkaebrvpilmoilkpfvvkttxasjatcirjznntituxwvnmhayeckjhtoaejcnkgotysmyjewzqlqkmmgfutpuwrnvdfdcamanecphrnwosijtowzomhhluguqauwfujopedkvenblzzwisrqxdfoztkkljouiejlioufhcrheuujawqmxjlluakawpetpdaxqqcaizvwzhnytncjyxsynsegjtwlindylonojxwcfroeeiqrouycguwgtnthidrhcztpvvewuayxwwrjcignlnpfvncfwokvgamoecridvaptzrprutcmhsrjtbfgnfarysgpjcfenyonefehsbyjqwkijgosjhvwxzcwsheulxqudrqbitqpgufisgxcvbrffgkiyzghzdcxtvjfhankpalkkoamgsubfqxddvwiupuofycrmyqerzbweodhprsnmspapjvzpmohmbkijroz",
    "vhxpeznjfrcwyswvxrwazkvjxkunixmudldkkjgrjrwbqostdbaonkmxchumktykulyyqecwoohmgkmqtuqyducgcylkdugauzqldpalqhtyozoldpmquhfqyzxqxhswyvsbhckshilzkaqdvxcuirdybrjwfwocegpgqzasyjkmjwrrxngtpmqyiyhynbpbvycrdcbmvzwftkyimtcutvgnhevscqwrnbnvqgfmaztcigmiqmzhbwqkjpleermdbmyotgkmhqokyeknloaepabcrtvxnfbsqpqkpqljpkgdwqbpkrpgnxouyhcsxazgjvwihoznjwsbtxufxcihghwwnxhljodeywuokwygorgnrcpqecyyhdxnypxgblyprbrapkxpkcjtiphpiezfbhkqmhxzxtmvovoqssyhzqtostxhtvcwyetucmxsfczzaowcbsqxlvswztcqrqdnsqetrinsqipbhsgwubfnejrwhwbyahcleifbfvbthedusbefvfhihsxijurrlandabevtipeimoorhaxqimsplpzxitkumgtxpezzjxvmgephxdutvjllgimnhphonbcyrfntrzvdkngzfqtzrzebcggptzmwkymgdpfeivullhzoqrzktceeqiwvhyamjkhvkpikieerojzigylgiejqsynqvmwdezlrkgapkvwdvomqulmeadppipwcmuegeihffqkxxzfwybgpojytvzzswfawr",
    "ixpkdqwocicgzcarndasnegozvshxsoquqoemdzecgbeckejhdpzptojpmbvgakalminrvyqygtrxoasskmjzyqonqgbjayusqpluakexoibnlktzxyivwrxvxvtotbnbqmxbjgzuzrzksmicxhzfoftpjakcskozlkhzectlzvdezblxyespmxtrtowjdzzkiohebrhqpfbwojbtecaqhvqpqqfxxtiehnncrbrgykxjjajanxrctamzthwfmyvamczexlertxzycdsgpauexfwwcuamjgsncinddvcmjoykpvmfloqvptpsnogojicmlygtvgffqoyzkwrjxtjufalfichgpvrnexwnlgxnmohaxpzqyrcdntltmijbkcaxzgmwmijtmfwnfedihjfzzzbqnemtozymeeiotwykqorbsbmkmuypguugnfalywciyjkdaicapgmzrmpsxpfkuvfsivpcgxcyqtjbzpgkzlwvfrmakortuoxhyjkuawkkecrmapzzajoaitvrutbhphvanuirvmbfzhewwcnokyvsknmzwstlxyyicmscyczwcotnayowjqjdstkpquobridaychqbigcgdfjpkefdseupllfobwmavfrdafyfhzbsengmvzinnxhgwxqnfwukygdevlhhuyeurgaoktnrhhelbwtmsefcikfzanwgycnexjmmjbdlybgxkdguiswzfksifgveynmbdyxgmfanfttn",
    "tfcqwrvhrytzgzadhrlueoknkqscfcgdknrrcwhenafvvzrnurzousdxuddwxlmgtcvazicuhhqpgyommceoumckjwpaernntgmhfdmglfzhkbexcudjwlrlgcspxzfqcqfevnynxbflfajelcwffycuooaegjvpfrfdezppucqdzibrnfkdsmnckwnuryzzuupfjfsbkmotggjddxztilwfyhmvjwvslosfiofqpvpmxhxnrmutqznhssusueourmzhyiyhbpsmhpgcgtsjrklsjwdfzexrajvmtzrkgduywhumarkfbhrlksvoazelnxrshwugkokvabvkpwqgjourlkojfblpmmuxnwwqolyiybulbpxgqdwqnanednwzeaqmmlryjypecbtwwzfgffnqrwywxdltjnzamgngpfglqukehfdhavhlacrvdbzalmceaipzgyxsdqwkvnfsrkgxoeasmidghrfwnewivgyzulgaftodfuxuubxbeeyjdgdrwuwnutflotxxhwmhwihrilgxcakuvzirlvdugxrcvdmpkcvshnfpqaunsdmwescckmozdsdtyswzctfutobkhkpnrjhoslxubweghlfjpgktpblasfnsidqmjdkgpzfjppbwzvrjudptfjqsxgsxurxgxqraunmfertruiwnowwcnparespordbzcoavocecygnkmuoyqolsvvmhxqozcwmgfnrmaijpsoikhhzfqz",
    "ycdfawqbganngifiqginmknsonjizzeppjfgpdzcsfncqyzegepxczrgmoraptlwjorcgcnotcsttahcejmfepyqpmxsyqbbtdwgjbhmmvpdhvjuqtvmtlcalhqzyycceqkmjymgjxgswljpszsahcnkouzryjhooznaiwyncjurhfmtbjkuwchxrbhcxynfclaziwrabdhugsvxxpbxhbgkguexkwvngkfwqbwzanwseyhxbeejprrfgwptovfrdzksexscvdchknpsohugtgtiaqqkhqzpbcgcpsbxqyrrojvvdfjuojwqqubeuqkietusfpqahpetfrzpgkndvvmlgajmmagvuqgujhjauzhxswaegimzbtvlzsztuwcrltsgwqzghfeamdvithfrvcntuvxknvkemnfreeubdmbtexwxjrmlyircuhihmocyyadxauwfhpcvmtndqfgdphxnreriacmlqqopdvitwnpybokpbuprvmyelrxhfvathqjcomysbcftmvbasdkkfjiimxyvcbwwdjbsqfamegtyvltrvdqgwekvqejceugavjgdztmdcjaughyxshvgmtlmynqberigkbayywchusuztneuxcthctgabgdmagdlokzsyyiuflllnajfqfgjleuenasbgnygfaebplxgmniqgucammqqeudxuamriowtjjjbppbebfubtzgskjxawkuzvnwborjtchuadrwwoqiyua",
];

fn levenshtein_distance(s1: &str, s2: &str) -> u32 {
    assert!(s1.len().max(s2.len()) < u32::MAX as usize / 2);
    assert!(s1.is_ascii() && s2.is_ascii());
    let (s1, s2) = if s1.len() > s2.len() {
        (s2.as_bytes(), s1.as_bytes())
    } else {
        (s1.as_bytes(), s2.as_bytes())
    };
    let m = s1.len();
    let row_elements = m + 1;
    let mut prev_row: Vec<u32> = (0..row_elements)
        .map(|i| u32::try_from(i).expect("init value"))
        .collect();
    let mut curr_row: Vec<u32> = vec![0; row_elements];
    for (j, ch2) in s2.iter().enumerate() {
        curr_row[0] = u32::try_from(j + 1).expect("first element");
        for (i, ch1) in s1.iter().enumerate() {
            let cost = u32::from(ch1 != ch2);
            curr_row[i + 1] = (prev_row[i + 1] + 1)
                .min(curr_row[i] + 1)
                .min(prev_row[i] + cost);
        }
        std::mem::swap(&mut prev_row, &mut curr_row);
    }
    *prev_row.last().expect("last element")
}

fn calculate_distances(word_list: &[String]) -> Vec<u32> {
    let list_length = word_list.len();
    let mut results = Vec::with_capacity((list_length * (list_length - 1)) / 2);
    for (i, word_a) in word_list.iter().take(list_length - 1).enumerate() {
        let (_, cmp_words) = word_list.split_at(i + 1);
        for word_b in cmp_words.iter() {
            results.push(levenshtein_distance(word_a, word_b));
        }
    }
    results
}

fn main() {
    let word_list: Vec<String> = WORDS.iter().map(|w| w.to_string()).collect();
    let (mut pairs, mut sum, mut total) = (0, 0u32, 0u64);
    for _ in 0..PASSES {
        let results = calculate_distances(std::hint::black_box(&word_list));
        pairs = results.len();
        sum = results.iter().fold(0, |acc, n| acc + n);
        total += sum as u64;
    }
    println!(
        "{} pairs, distances sum to {}; {} passes, {} in all",
        pairs, sum, PASSES, total
    );
}
